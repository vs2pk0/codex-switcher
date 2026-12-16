use crate::account::{replace_file_atomic, write_bytes_atomic};
use crate::system_command;
mod compaction_metadata;
mod desktop_state;
mod item_ids;
mod portable_history;
mod portable_lineage;
mod recovery_context;
mod streaming_repair;
use compaction_metadata::{repair_compaction_metadata, retain_compacted_history};
use recovery_context::{recover_rollout_context, LocalRecoveryContext};
#[cfg(test)]
use recovery_context::{LOCAL_RECOVERY_CONTEXT_MAX_BYTES, LOCAL_RECOVERY_CONTEXT_TRIGGER_BYTES};

/// 同一线程多段 rollout（history_base 续写链）的解析与合并。
mod lineage;
mod markdown;
use base64::{engine::general_purpose, Engine as _};
use item_ids::{repair_record_item_ids, rewrite_rollout_item_ids};
use lineage::{
    lineage_projection_targets, materialize_lineage, physical_rollout_id, resolve_lineage,
    RolloutLineage, SegmentInput, SegmentProjectionTarget,
};
pub use markdown::MarkdownExportResult;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionRecord {
    pub id: String,
    pub title: String,
    pub project_name: String,
    pub project_path: String,
    pub path: String,
    pub updated_at: i64,
    pub message_count: Option<usize>,
    pub char_count: Option<usize>,
    pub approximate_tokens: usize,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionVisibilityRepairItem {
    pub instance_id: String,
    pub instance_name: String,
    pub target_provider: String,
    pub changed_rollout_file_count: usize,
    pub updated_sqlite_row_count: usize,
    pub updated_sqlite_timestamp_row_count: usize,
    pub added_session_index_entry_count: usize,
    pub updated_session_index_entry_count: usize,
    pub backup_dir: Option<String>,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexTrashedSessionRecord {
    pub id: String,
    pub title: String,
    pub original_path: String,
    pub trash_path: String,
    pub deleted_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionTokenStats {
    pub session_id: String,
    pub approximate_tokens: usize,
    pub char_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionTrashSummary {
    pub moved: usize,
    pub restored: usize,
    /// 从回收站永久删除的会话数量。
    #[serde(default)]
    pub purged: usize,
    pub failed: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionMutationResult {
    pub session_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    pub backup_path: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionContentPage {
    pub session_id: String,
    pub cursor: u64,
    pub next_cursor: Option<u64>,
    pub turns: Vec<CodexSessionTurn>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionTurn {
    pub id: String,
    pub timestamp: String,
    pub messages: Vec<CodexSessionMessage>,
    pub technical_item_count: usize,
    pub can_delete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionMessage {
    pub id: String,
    pub role: String,
    pub phase: String,
    pub timestamp: String,
    pub text: String,
    pub attachments: Vec<CodexSessionAttachment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionAttachment {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub source_path: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: u64,
    pub available: bool,
    pub inline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionAsset {
    pub data_url: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionTurnMutationResult {
    pub session_id: String,
    pub deleted_turn_id: String,
    pub backup_id: String,
    pub backup_path: String,
    pub removed_bytes: u64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionMessageMutationResult {
    pub session_id: String,
    pub deleted_message_ids: Vec<String>,
    pub backup_id: String,
    pub backup_path: String,
    pub removed_bytes: u64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionVisibilityRepairSummary {
    pub scanned: usize,
    pub repaired: usize,
    pub instance_count: usize,
    pub mutated_instance_count: usize,
    pub changed_rollout_file_count: usize,
    pub updated_sqlite_row_count: usize,
    pub updated_sqlite_timestamp_row_count: usize,
    pub added_session_index_entry_count: usize,
    pub updated_session_index_entry_count: usize,
    pub updated_catalog_row_count: usize,
    pub verified_visible_session_count: usize,
    pub skipped_non_sidebar_session_count: usize,
    pub remaining_invisible_session_count: usize,
    pub created_local_project_count: usize,
    pub assigned_local_project_session_count: usize,
    pub verified_local_project_count: usize,
    pub skipped_local_project_session_count: usize,
    pub recreated_generated_image_count: usize,
    pub verified_generated_image_count: usize,
    pub invalid_generated_image_count: usize,
    pub reset_history_projection_count: usize,
    #[serde(default)]
    pub recovered_context_count: usize,
    pub desktop_reload_required: bool,
    pub desktop_reload_performed: bool,
    pub backup_dirs: Vec<String>,
    pub items: Vec<CodexSessionVisibilityRepairItem>,
    /// 单个会话无法修复时的警告；不会中断同批次其他会话。
    pub warnings: Vec<String>,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionModelCompatibilityRepairSummary {
    pub target_provider: String,
    pub repaired_rollout_file_count: usize,
    pub rewritten_rollout_model_field_count: usize,
    pub synchronized_rollout_provider_count: usize,
    pub removed_encrypted_reasoning_item_count: usize,
    pub removed_encrypted_compaction_item_count: usize,
    #[serde(default)]
    pub repaired_item_id_count: usize,
    #[serde(default)]
    pub repaired_compaction_metadata_count: usize,
    #[serde(default)]
    pub rebuilt_protocol_context_count: usize,
    #[serde(default)]
    pub reduced_protocol_context_count: usize,
    pub repaired_thread_count: usize,
    pub synchronized_catalog_row_count: usize,
    pub repaired_database_count: usize,
    pub backup_dirs: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionVisibilityRepairInstanceOption {
    pub id: String,
    pub name: String,
    pub user_data_dir: String,
    pub current_provider: String,
    pub is_default: bool,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionVisibilityRepairInstanceList {
    pub default_instance_id: String,
    pub instances: Vec<CodexSessionVisibilityRepairInstanceOption>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CodexSessionVisibilityRepairProviderSource {
    Config,
    Sqlite,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionVisibilityRepairProviderOption {
    pub id: String,
    pub sources: Vec<CodexSessionVisibilityRepairProviderSource>,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionVisibilityRepairProviderList {
    pub default_provider: String,
    pub providers: Vec<CodexSessionVisibilityRepairProviderOption>,
}

#[derive(Debug, Clone)]
struct SessionRepairRecord {
    id: String,
    title: String,
    path: PathBuf,
    updated_at: i64,
}

/// 一条会话记录及其背后的物理段链。
struct SessionLineageEntry {
    lineage: RolloutLineage,
    record: CodexSessionRecord,
}

#[derive(Debug, Default)]
struct DesktopCatalogRepairResult {
    updated: usize,
    verified: usize,
    skipped: usize,
    missing_ids: Vec<String>,
    backup_dir: Option<String>,
}

#[derive(Debug, Default)]
struct DesktopProjectRepairResult {
    created: usize,
    updated_assignments: usize,
    verified_projects: usize,
    verified_assignments: usize,
    skipped: usize,
    backup_dir: Option<String>,
}

#[derive(Debug, Default)]
struct GeneratedImageRepairResult {
    recreated: usize,
    verified: usize,
    invalid: usize,
}

impl GeneratedImageRepairResult {
    fn add(&mut self, other: Self) {
        self.recreated += other.recreated;
        self.verified += other.verified;
        self.invalid += other.invalid;
    }
}

#[derive(Debug, Default)]
struct LocalImageRepairResult {
    images: GeneratedImageRepairResult,
    changed_rollout_files: usize,
    changed_session_ids: HashSet<String>,
    backup_dirs: Vec<String>,
    /// 因为是其他会话 history_base 的祖先、前缀不允许改动而被跳过的会话 ID。
    skipped_protected_ancestors: Vec<String>,
}

/// rollout 文件重写结果：除了改动数与备份目录，还记录被前缀保护跳过的祖先会话。
#[derive(Debug, Default)]
struct RolloutRewriteOutcome {
    changed: usize,
    recovered_contexts: usize,
    changed_session_ids: HashSet<String>,
    backup_dirs: Vec<String>,
    skipped_protected_ancestors: Vec<String>,
    warnings: Vec<String>,
}

/// 被 fork 子会话 `history_base` 引用的祖先 rollout：thread_id -> 受保护的前缀字节数。
///
/// 子会话把祖先文件 `end_byte_offset` 之前的字节当作自己不可变的历史前缀，
/// 一旦这段字节被改写（重排 ordinal、重写 provider、删行），所有子会话的历史都会失效。
type ProtectedRolloutPrefixes = HashMap<String, u64>;

/// 查某个 rollout 文件受保护的前缀字节数：history_base 引用的是物理段 id，
/// 续写段的物理 id 来自文件名后缀，首段与逻辑线程 id 相同。
fn protected_prefix_bytes(
    protected: &ProtectedRolloutPrefixes,
    path: &Path,
    logical_id: &str,
) -> Option<u64> {
    protected
        .get(&physical_rollout_id(path, logical_id))
        .copied()
        .filter(|bytes| *bytes > 0)
}

/// 判断重写后的内容是否原样保留了受保护前缀。
fn rollout_prefix_preserved(original: &str, rewritten: &str, protected_bytes: u64) -> bool {
    let Ok(protected_bytes) = usize::try_from(protected_bytes) else {
        return false;
    };
    let original = original.as_bytes();
    let rewritten = rewritten.as_bytes();
    original.len() >= protected_bytes
        && rewritten.len() >= protected_bytes
        && original[..protected_bytes] == rewritten[..protected_bytes]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PaginatedRolloutProjectionTarget {
    next_byte_offset: i64,
    next_ordinal: i64,
    turn_count: usize,
}

#[derive(Debug, Clone)]
struct ParsedSessionTurn {
    public: CodexSessionTurn,
    start_offset: u64,
    end_offset: u64,
    complete: bool,
    response_item_ids: HashSet<String>,
    response_item_fingerprints: HashMap<String, usize>,
}

#[derive(Debug)]
struct SessionMessageDeletionPlan {
    message_ids: Vec<String>,
    line_offsets: HashSet<u64>,
    response_item_ids: HashSet<String>,
    response_item_fingerprints: HashMap<String, usize>,
}

#[derive(Debug)]
struct SessionTurnAccumulator {
    id: String,
    timestamp: String,
    start_offset: u64,
    end_offset: u64,
    complete: bool,
    response_messages: Vec<CodexSessionMessage>,
    fallback_user_messages: Vec<CodexSessionMessage>,
    fallback_assistant_messages: Vec<CodexSessionMessage>,
    local_image_paths: Vec<String>,
    technical_item_count: usize,
    response_item_ids: HashSet<String>,
    response_item_fingerprints: HashMap<String, usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionFileFingerprint {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

#[derive(Debug, Clone)]
pub struct SessionStore {
    codex_home: PathBuf,
}

impl Default for SessionStore {
    fn default() -> Self {
        let codex_home = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
            .unwrap_or_else(|| PathBuf::from(".codex"));
        Self::new(codex_home)
    }
}

impl SessionStore {
    pub fn new(codex_home: PathBuf) -> Self {
        Self { codex_home }
    }

    /// Repair only the removed OpenCodex provider. Never retag unrelated providers
    /// or rewrite message/image content. Include archived and empty conversations,
    /// which older Engine history migrations did not cover.
    pub(crate) fn repair_missing_opencodex_provider(&self) -> Result<(), String> {
        let config_path = self.codex_home.join("config.toml");
        let content = match fs::read_to_string(&config_path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("读取实例配置失败：{error}")),
        };
        let mut config = content
            .parse::<toml_edit::Document>()
            .map_err(|error| format!("实例 config.toml 无效：{error}"))?;
        if config
            .get("model_providers")
            .and_then(|item| item.get("opencodex"))
            .is_some()
        {
            return Ok(());
        }
        let mut config_changed = false;
        if config
            .get("model_provider")
            .and_then(toml_edit::Item::as_str)
            == Some("opencodex")
        {
            config["model_provider"] = toml_edit::value("openai");
            config_changed = true;
        }
        if let Some(profiles) = config
            .get_mut("profiles")
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            for (_, profile) in profiles.iter_mut() {
                if profile
                    .get("model_provider")
                    .and_then(toml_edit::Item::as_str)
                    == Some("opencodex")
                {
                    profile["model_provider"] = toml_edit::value("openai");
                    config_changed = true;
                }
            }
        }
        if config_changed {
            let backup = self.codex_home.join(format!(
                "config.toml.opencodex-repair-{:016x}.bak",
                rand::random::<u64>()
            ));
            fs::copy(&config_path, backup).map_err(|error| format!("备份实例配置失败：{error}"))?;
            write_bytes_atomic(&config_path, config.to_string().as_bytes())?;
        }

        let token = regex::Regex::new(r#""model_provider"\s*:\s*"opencodex""#)
            .map_err(|error| error.to_string())?;
        let mut directories = vec![
            self.sessions_dir(),
            self.codex_home.join("archived_sessions"),
        ];
        while let Some(directory) = directories.pop() {
            if !directory.exists()
                || fs::symlink_metadata(&directory)
                    .map_err(|e| e.to_string())?
                    .file_type()
                    .is_symlink()
            {
                continue;
            }
            for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let kind = entry.file_type().map_err(|e| e.to_string())?;
                let path = entry.path();
                if kind.is_dir() {
                    directories.push(path);
                    continue;
                }
                if !kind.is_file()
                    || path.extension().and_then(|value| value.to_str()) != Some("jsonl")
                {
                    continue;
                }
                let input = fs::File::open(&path).map_err(|e| e.to_string())?;
                let mut reader = BufReader::new(input);
                let mut line = String::new();
                let mut offset = 0u64;
                let mut output: Option<fs::File> = None;
                loop {
                    line.clear();
                    let bytes = reader.read_line(&mut line).map_err(|e| e.to_string())?;
                    if bytes == 0 {
                        break;
                    }
                    if let Ok(mut value) = serde_json::from_str::<Value>(&line) {
                        if value.get("type").and_then(Value::as_str) == Some("session_meta")
                            && value
                                .pointer("/payload/model_provider")
                                .and_then(Value::as_str)
                                == Some("opencodex")
                        {
                            value["payload"]["model_provider"] = Value::String("openai".into());
                            for found in token.find_iter(&line) {
                                let replacement = format!(
                                    "{}{}",
                                    r#""model_provider":"openai""#,
                                    " ".repeat(found.len() - r#""model_provider":"openai""#.len())
                                );
                                let mut repaired = line.clone();
                                repaired.replace_range(found.range(), &replacement);
                                // Verify the exact payload change, not a token in quoted user text.
                                if serde_json::from_str::<Value>(&repaired).ok().as_ref()
                                    != Some(&value)
                                {
                                    continue;
                                }
                                if output.is_none() {
                                    let backup = path.with_extension(format!(
                                        "jsonl.opencodex-repair-{:016x}.bak",
                                        rand::random::<u64>()
                                    ));
                                    fs::copy(&path, backup)
                                        .map_err(|e| format!("备份会话失败：{e}"))?;
                                    output = Some(
                                        fs::OpenOptions::new()
                                            .write(true)
                                            .open(&path)
                                            .map_err(|e| e.to_string())?,
                                    );
                                }
                                let file = output.as_mut().unwrap();
                                // Fixed-length in-place token patch preserves append handles and
                                // offsets used by running clients; never truncate or replace a rollout.
                                file.seek(SeekFrom::Start(offset + found.start() as u64))
                                    .map_err(|e| e.to_string())?;
                                file.write_all(replacement.as_bytes())
                                    .map_err(|e| e.to_string())?;
                                break;
                            }
                        }
                    }
                    offset += bytes as u64;
                }
                if let Some(file) = output {
                    file.sync_all().map_err(|e| e.to_string())?;
                }
            }
        }

        let canonical_home = fs::canonicalize(&self.codex_home).map_err(|e| e.to_string())?;
        for path in self.sqlite_candidate_paths() {
            let canonical_path = fs::canonicalize(&path).map_err(|e| e.to_string())?;
            if !canonical_path.starts_with(&canonical_home) {
                return Err(format!(
                    "会话数据库指向实例目录之外，已停止修复：{}",
                    path.display()
                ));
            }
            let mut connection = Connection::open(&path).map_err(|e| e.to_string())?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| e.to_string())?;
            let mut updates = Vec::new();
            for table in ["threads", "local_thread_catalog"] {
                let columns = sqlite_table_columns_with_connection(&connection, table)?;
                if !columns.contains("model_provider") {
                    continue;
                }
                let local = if table == "local_thread_catalog" && columns.contains("host_id") {
                    " AND host_id = 'local'"
                } else {
                    ""
                };
                let predicate = format!("model_provider = 'opencodex'{local}");
                let count: usize = connection
                    .query_row(
                        &format!("SELECT COUNT(*) FROM {table} WHERE {predicate}"),
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|e| e.to_string())?;
                if count > 0 {
                    updates.push(format!(
                        "UPDATE {table} SET model_provider = 'openai' WHERE {predicate}"
                    ));
                }
            }
            if updates.is_empty() {
                continue;
            }
            // VACUUM INTO includes committed WAL pages, unlike copying only the DB file.
            let backup = path.with_extension(format!(
                "sqlite.opencodex-repair-{:016x}.bak",
                rand::random::<u64>()
            ));
            connection
                .execute("VACUUM INTO ?1", [backup.to_string_lossy().as_ref()])
                .map_err(|e| format!("备份会话数据库失败：{e}"))?;
            let transaction = connection.transaction().map_err(|e| e.to_string())?;
            for sql in updates {
                transaction.execute(&sql, []).map_err(|e| e.to_string())?;
            }
            if sqlite_table_exists_with_connection(&transaction, "local_thread_catalog_metadata")? {
                transaction.execute("UPDATE local_thread_catalog_metadata SET catalog_revision = catalog_revision + 1 WHERE id = 1", []).map_err(|e| e.to_string())?;
            }
            transaction.commit().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub fn repair_visibility(&self) -> Result<CodexSessionVisibilityRepairSummary, String> {
        self.repair_visibility_with_options(None, None, None, None, None)
    }

    pub fn synchronize_model_provider(&self, target_provider: &str) -> Result<usize, String> {
        let target_provider = target_provider.trim();
        if target_provider.is_empty() {
            return Err("Codex model_provider 不能为空".to_string());
        }
        let mut updated = 0usize;
        for db_path in self.sqlite_candidate_paths() {
            let connection = Connection::open(&db_path).map_err(|error| {
                format!(
                    "打开 Codex 会话数据库失败 ({}): {}",
                    db_path.display(),
                    error
                )
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置 Codex 会话数据库等待时间失败: {}", error))?;
            let threads_columns = sqlite_table_columns_with_connection(&connection, "threads")?;
            let catalog_columns =
                sqlite_table_columns_with_connection(&connection, "local_thread_catalog")?;
            let thread_count = if threads_columns.contains("model_provider") {
                connection
                    .query_row(
                        "SELECT COUNT(*) FROM threads WHERE COALESCE(model_provider, '') <> ?1",
                        params![target_provider],
                        |row| row.get::<_, usize>(0),
                    )
                    .map_err(|error| format!("检查 Codex 会话 provider 失败: {}", error))?
            } else {
                0
            };
            let catalog_count = if catalog_columns.contains("model_provider") {
                let local_only = if catalog_columns.contains("host_id") {
                    " AND host_id = 'local'"
                } else {
                    ""
                };
                connection
                    .query_row(
                        &format!(
                            "SELECT COUNT(*) FROM local_thread_catalog WHERE COALESCE(model_provider, '') <> ?1{local_only}"
                        ),
                        params![target_provider],
                        |row| row.get::<_, usize>(0),
                    )
                    .map_err(|error| format!("检查 Codex 侧栏 provider 失败: {}", error))?
            } else {
                0
            };
            if thread_count == 0 && catalog_count == 0 {
                continue;
            }
            drop(connection);
            backup_sqlite_file(&db_path)?;

            let mut connection = Connection::open(&db_path).map_err(|error| {
                format!(
                    "重新打开 Codex 会话数据库失败 ({}): {}",
                    db_path.display(),
                    error
                )
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置 Codex 会话数据库等待时间失败: {}", error))?;
            let transaction = connection
                .transaction()
                .map_err(|error| format!("开启 Codex provider 同步事务失败: {}", error))?;
            if thread_count > 0 {
                updated += transaction
                    .execute(
                        "UPDATE threads SET model_provider = ?1 WHERE COALESCE(model_provider, '') <> ?1",
                        params![target_provider],
                    )
                    .map_err(|error| format!("同步 Codex 会话 provider 失败: {}", error))?;
            }
            if catalog_count > 0 {
                let local_only = if catalog_columns.contains("host_id") {
                    " AND host_id = 'local'"
                } else {
                    ""
                };
                updated += transaction
                    .execute(
                        &format!(
                            "UPDATE local_thread_catalog SET model_provider = ?1 WHERE COALESCE(model_provider, '') <> ?1{local_only}"
                        ),
                        params![target_provider],
                    )
                    .map_err(|error| format!("同步 Codex 侧栏 provider 失败: {}", error))?;
                if sqlite_table_exists_with_connection(
                    &transaction,
                    "local_thread_catalog_metadata",
                )? {
                    transaction
                        .execute(
                            "UPDATE local_thread_catalog_metadata SET catalog_revision = catalog_revision + 1 WHERE id = 1",
                            [],
                        )
                        .map_err(|error| format!("更新 Codex 侧栏目录版本失败: {}", error))?;
                }
            }
            transaction
                .commit()
                .map_err(|error| format!("提交 Codex provider 同步失败: {}", error))?;
        }
        Ok(updated)
    }

    /// 在实例停止期间保存历史图片，避免重启后仍引用已清理的剪贴板临时文件。
    /// 只修复图片和受影响的分页投影，不执行模型、上下文或会话可见性的深度修复。
    pub(crate) fn preserve_images_before_restart(&self) -> Result<Vec<String>, String> {
        let protected = self.protected_rollout_prefixes();
        let mut warnings = Vec::new();
        let mut changed_records = Vec::new();
        let mut changed_ids = HashSet::new();
        for directory in [
            self.sessions_dir(),
            self.codex_home.join("archived_sessions"),
        ] {
            for path in collect_jsonl_files(&directory)? {
                let header = match read_session_record_header(&path) {
                    Ok(header) => header,
                    Err(error) => {
                        warnings.push(format!("图片恢复跳过 {}：{error}", path.display()));
                        continue;
                    }
                };
                let Some(id) = header.id else { continue };
                let record = SessionRepairRecord {
                    id,
                    title: String::new(),
                    updated_at: 0,
                    path,
                };
                let records = std::slice::from_ref(&record);
                match self.repair_generated_images(records) {
                    Ok(result) if result.invalid > 0 => warnings.push(format!(
                        "会话 {} 的 {} 张生成图片无法从内嵌数据恢复",
                        record.id, result.invalid
                    )),
                    Err(error) => warnings.push(error),
                    _ => {}
                }
                match self.repair_local_image_attachments(records, &protected) {
                    Ok(result) => {
                        if result.changed_rollout_files > 0 {
                            changed_ids.insert(record.id.clone());
                            changed_records.push(record);
                        }
                        if result.images.invalid > 0 {
                            warnings.push(format!(
                                "{} 张历史图片无法从会话内嵌数据恢复",
                                result.images.invalid
                            ));
                        }
                        if !result.skipped_protected_ancestors.is_empty() {
                            warnings.push(format!(
                                "以下会话的图片路径位于受保护的分段历史中，已保留原始历史：{}",
                                result.skipped_protected_ancestors.join(", ")
                            ));
                        }
                    }
                    Err(error) => warnings.push(error),
                }
            }
        }
        if !changed_records.is_empty() {
            let (_, _, projection_warnings) =
                self.reset_stale_thread_history_projections(&changed_records, &changed_ids)?;
            warnings.extend(projection_warnings);
        }
        Ok(warnings)
    }

    pub fn repair_model_compatibility(
        &self,
        target_provider: &str,
    ) -> Result<CodexSessionModelCompatibilityRepairSummary, String> {
        let target_provider = target_provider.trim();
        if target_provider.is_empty() {
            return Err("Codex model_provider 不能为空".to_string());
        }

        if target_provider != "openai" {
            crate::api_model_settings::ensure_portable_tool_replay(&self.codex_home)?;
        }

        let mut summary = CodexSessionModelCompatibilityRepairSummary {
            target_provider: target_provider.to_string(),
            repaired_rollout_file_count: 0,
            rewritten_rollout_model_field_count: 0,
            synchronized_rollout_provider_count: 0,
            removed_encrypted_reasoning_item_count: 0,
            removed_encrypted_compaction_item_count: 0,
            repaired_item_id_count: 0,
            repaired_compaction_metadata_count: 0,
            rebuilt_protocol_context_count: 0,
            reduced_protocol_context_count: 0,
            repaired_thread_count: 0,
            synchronized_catalog_row_count: 0,
            repaired_database_count: 0,
            backup_dirs: Vec::new(),
            warnings: Vec::new(),
        };

        let target_model = self.read_repair_model(target_provider)?;
        let mut changed_records = Vec::new();
        let mut changed_ids = HashSet::new();
        let mut paths = collect_jsonl_files(&self.sessions_dir())?;
        paths.extend(collect_jsonl_files(
            &self.codex_home.join("archived_sessions"),
        )?);
        let mut protected = ProtectedRolloutPrefixes::new();
        let mut header_ids = HashMap::<PathBuf, Option<String>>::with_capacity(paths.len());
        let mut segment_lookup = RolloutSegmentLookup::new();
        for path in &paths {
            let id = read_session_record_header_with_title(path, false)
                .ok()
                .and_then(|header| header.id);
            if let Some(base) = read_rollout_history_base(path) {
                let slot = protected.entry(base.thread_id).or_insert(0);
                *slot = (*slot).max(base.end_byte_offset);
            }
            if let Some(logical_id) = id.as_deref() {
                let physical_id = physical_rollout_id(path, logical_id);
                let len = fs::metadata(path).map(|m| m.len()).unwrap_or_default();
                segment_lookup
                    .entry(physical_id)
                    .or_default()
                    .push((len, path.clone()));
            }
            header_ids.insert(path.clone(), id);
        }
        let protocol_records =
            self.session_lineage_entries_from_paths_with_titles(paths.clone(), false)?;
        for path in paths {
            let cached_id = header_ids.get(&path).and_then(|id| id.clone());
            // 被后继段引用的前缀必须保持字节级不变，只改写前缀之后的记录。
            let protected_prefix = if protected.is_empty() {
                0
            } else {
                cached_id
                    .as_deref()
                    .and_then(|id| protected_prefix_bytes(&protected, &path, id))
                    .unwrap_or(0)
            };
            let Some((model_rewrite, rewrite_stats)) =
                prepare_rollout_model_compatibility_rewrite_guarded(
                    &path,
                    target_provider,
                    target_model.as_deref(),
                    protected_prefix,
                )?
            else {
                continue;
            };
            if let (Some(normalized), _) = streaming_repair::prepare_visibility(
                &model_rewrite.path,
                None,
                protected_prefix,
                false,
                true,
            )? {
                normalized.commit(&model_rewrite.path)?;
            }
            let backup_path = self.backup_session_file(&path, "model-compatibility")?;
            model_rewrite.commit(&path)?;
            preserve_file_mtime(&backup_path, &path);
            if let Some(logical_id) = cached_id.as_deref() {
                let physical_id = physical_rollout_id(&path, logical_id);
                if let Some(entries) = segment_lookup.get_mut(&physical_id) {
                    let new_len = fs::metadata(&path).map(|m| m.len()).unwrap_or_default();
                    for (len, candidate_path) in entries.iter_mut() {
                        if candidate_path == &path {
                            *len = new_len;
                        }
                    }
                }
            }
            if let Some(backup_dir) = backup_path.parent() {
                let backup_dir = backup_dir.to_string_lossy().to_string();
                if !summary.backup_dirs.contains(&backup_dir) {
                    summary.backup_dirs.push(backup_dir);
                }
            }
            summary.repaired_rollout_file_count += 1;
            summary.rewritten_rollout_model_field_count += rewrite_stats.rewritten_model_fields;
            summary.synchronized_rollout_provider_count += rewrite_stats.synchronized_providers;
            summary.removed_encrypted_reasoning_item_count +=
                rewrite_stats.removed_encrypted_reasoning_items;
            summary.removed_encrypted_compaction_item_count +=
                rewrite_stats.removed_encrypted_compaction_items;
            summary.repaired_item_id_count += rewrite_stats.repaired_item_ids;
            summary.repaired_compaction_metadata_count +=
                rewrite_stats.repaired_compaction_metadata;
            let resolved_id = match cached_id {
                Some(id) => Some(id),
                None => read_session_record_header_with_title(&path, false)?.id,
            };
            if let Some(id) = resolved_id {
                changed_ids.insert(id.clone());
                changed_records.push(SessionRepairRecord {
                    id,
                    path,
                    title: String::new(),
                    updated_at: 0,
                });
            }
        }
        // Protocol snapshots must be appended to the current lineage head. A
        // snapshot appended to an ancestor after its retained cutoff is invisible
        // to the running thread, even though it appears in the physical file.
        for entry in protocol_records {
            let session = entry.record;
            let path = PathBuf::from(&session.path);
            let result = (|| -> Result<Option<bool>, String> {
                let Some((compacted, reduced)) =
                    portable_history::build_protocol_compaction_with_lookup(
                        &self.codex_home,
                        &path,
                        target_provider,
                        Some(&segment_lookup),
                    )?
                else {
                    return Ok(None);
                };
                let staged = streaming_repair::prepare_compaction(&path, compacted)?;
                let backup = self.backup_session_file(&path, "protocol-migration")?;
                staged.commit(&path)?;
                preserve_file_mtime(&backup, &path);
                if let Some(directory) = backup.parent() {
                    let directory = directory.to_string_lossy().into_owned();
                    if !summary.backup_dirs.contains(&directory) {
                        summary.backup_dirs.push(directory);
                    }
                }
                Ok(Some(reduced))
            })();
            match result {
                Ok(Some(reduced)) => {
                    summary.rebuilt_protocol_context_count += 1;
                    summary.reduced_protocol_context_count += usize::from(reduced);
                    changed_ids.insert(session.id.clone());
                    if !changed_records.iter().any(|record| record.path == path) {
                        summary.repaired_rollout_file_count += 1;
                        changed_records.push(SessionRepairRecord {
                            id: session.id,
                            path,
                            title: session.title,
                            updated_at: session.updated_at,
                        });
                    }
                }
                Ok(None) => {}
                Err(error) => summary.warnings.push(format!(
                    "会话 {} 的协议上下文迁移未完成：{error}",
                    session.id
                )),
            }
        }
        let (lineage_records, lineage_backups) =
            self.migrate_portable_lineage(target_provider, target_model.as_deref(), None)?;
        summary.backup_dirs.extend(lineage_backups);
        for record in lineage_records {
            changed_ids.insert(record.id.clone());
            if !changed_records
                .iter()
                .any(|existing| existing.path == record.path)
            {
                summary.repaired_rollout_file_count += 1;
                changed_records.push(record);
            }
        }
        if !changed_records.is_empty() {
            let (_, backup_dirs, warnings) =
                self.reset_stale_thread_history_projections(&changed_records, &changed_ids)?;
            summary.backup_dirs.extend(backup_dirs);
            summary.warnings.extend(warnings);
        }

        for db_path in self.sqlite_candidate_paths() {
            let connection = Connection::open(&db_path).map_err(|error| {
                format!(
                    "打开 Codex 会话数据库失败 ({}): {}",
                    db_path.display(),
                    error
                )
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置 Codex 会话数据库等待时间失败: {}", error))?;

            let thread_columns = sqlite_table_columns_with_connection(&connection, "threads")?;
            let catalog_columns =
                sqlite_table_columns_with_connection(&connection, "local_thread_catalog")?;
            let has_thread_provider = thread_columns.contains("model_provider");
            let has_thread_model = thread_columns.contains("model");
            let has_thread_effort = thread_columns.contains("reasoning_effort");

            let mut thread_predicates = Vec::new();
            if has_thread_provider {
                thread_predicates.push("COALESCE(model_provider, '') <> ?1");
            }
            if has_thread_model {
                thread_predicates.push("COALESCE(model, '') <> ''");
            }
            if has_thread_effort {
                thread_predicates.push("COALESCE(reasoning_effort, '') <> ''");
            }
            let thread_count = if thread_predicates.is_empty() {
                0
            } else {
                let sql = format!(
                    "SELECT COUNT(*) FROM threads WHERE {}",
                    thread_predicates.join(" OR ")
                );
                if has_thread_provider {
                    connection
                        .query_row(&sql, params![target_provider], |row| row.get::<_, usize>(0))
                        .map_err(|error| format!("检查 Codex 会话模型兼容性失败: {}", error))?
                } else {
                    connection
                        .query_row(&sql, [], |row| row.get::<_, usize>(0))
                        .map_err(|error| format!("检查 Codex 会话模型兼容性失败: {}", error))?
                }
            };

            let catalog_count = if catalog_columns.contains("model_provider") {
                let local_only = if catalog_columns.contains("host_id") {
                    " AND host_id = 'local'"
                } else {
                    ""
                };
                connection
                    .query_row(
                        &format!(
                            "SELECT COUNT(*) FROM local_thread_catalog WHERE COALESCE(model_provider, '') <> ?1{local_only}"
                        ),
                        params![target_provider],
                        |row| row.get::<_, usize>(0),
                    )
                    .map_err(|error| format!("检查 Codex 侧栏 provider 失败: {}", error))?
            } else {
                0
            };

            if thread_count == 0 && catalog_count == 0 {
                continue;
            }
            drop(connection);

            let backup_dir = backup_sqlite_file(&db_path)?;
            if !summary.backup_dirs.contains(&backup_dir) {
                summary.backup_dirs.push(backup_dir);
            }

            let mut connection = Connection::open(&db_path).map_err(|error| {
                format!(
                    "重新打开 Codex 会话数据库失败 ({}): {}",
                    db_path.display(),
                    error
                )
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置 Codex 会话数据库等待时间失败: {}", error))?;
            let transaction = connection
                .transaction()
                .map_err(|error| format!("开启 Codex 会话模型修复事务失败: {}", error))?;

            if thread_count > 0 {
                let mut assignments = Vec::new();
                if has_thread_provider {
                    assignments.push("model_provider = ?1");
                }
                if has_thread_model {
                    assignments.push("model = NULL");
                }
                if has_thread_effort {
                    assignments.push("reasoning_effort = NULL");
                }
                let sql = format!(
                    "UPDATE threads SET {} WHERE {}",
                    assignments.join(", "),
                    thread_predicates.join(" OR ")
                );
                let updated = if has_thread_provider {
                    transaction.execute(&sql, params![target_provider])
                } else {
                    transaction.execute(&sql, [])
                }
                .map_err(|error| format!("修复 Codex 会话模型兼容性失败: {}", error))?;
                summary.repaired_thread_count += updated;
            }

            if catalog_count > 0 {
                let local_only = if catalog_columns.contains("host_id") {
                    " AND host_id = 'local'"
                } else {
                    ""
                };
                summary.synchronized_catalog_row_count += transaction
                    .execute(
                        &format!(
                            "UPDATE local_thread_catalog SET model_provider = ?1 WHERE COALESCE(model_provider, '') <> ?1{local_only}"
                        ),
                        params![target_provider],
                    )
                    .map_err(|error| format!("同步 Codex 侧栏 provider 失败: {}", error))?;
                if sqlite_table_exists_with_connection(
                    &transaction,
                    "local_thread_catalog_metadata",
                )? {
                    transaction
                        .execute(
                            "UPDATE local_thread_catalog_metadata SET catalog_revision = catalog_revision + 1 WHERE id = 1",
                            [],
                        )
                        .map_err(|error| format!("更新 Codex 侧栏目录版本失败: {}", error))?;
                }
            }

            transaction
                .commit()
                .map_err(|error| format!("提交 Codex 会话模型修复失败: {}", error))?;
            summary.repaired_database_count += 1;
        }

        Ok(summary)
    }

    pub fn list_sessions(
        &self,
        title_query: Option<String>,
        content_query: Option<String>,
    ) -> Result<Vec<CodexSessionRecord>, String> {
        let title_query = normalize_query(title_query);
        let content_query = normalize_query(content_query);
        let custom_titles = self.read_session_titles();
        let mut sessions = Vec::new();
        for entry in self.session_lineage_entries()? {
            let SessionLineageEntry {
                lineage,
                mut record,
            } = entry;
            if let Some(title) = custom_titles.get(&record.id) {
                record.title = title.clone();
            }
            if let Some(query) = title_query.as_deref() {
                if !record.title.to_lowercase().contains(query) {
                    continue;
                }
            }
            if let Some(query) = content_query.as_deref() {
                // 多段会话要搜索拼接后的完整历史，而不只是当前写入段。
                let read_path = materialize_lineage(&lineage, &self.lineage_cache_dir())?;
                if !session_file_contains_query(&read_path, query)? {
                    continue;
                }
            }
            sessions.push(record);
        }
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        Ok(sessions)
    }

    fn canonical_session_records(&self) -> Result<Vec<CodexSessionRecord>, String> {
        Ok(self
            .session_lineage_entries()?
            .into_iter()
            .map(|entry| entry.record)
            .collect())
    }

    /// 按逻辑线程 id 归并 sessions 目录下的所有 rollout：同一线程被 Codex 切成多段时，
    /// 列表记录的路径是当前写入段，大小/Token 是各段有效字节的合计，标题取首段。
    fn session_lineage_entries(&self) -> Result<Vec<SessionLineageEntry>, String> {
        self.session_lineage_entries_from_paths(collect_jsonl_files(&self.sessions_dir())?)
    }

    fn session_lineage_entries_from_paths(
        &self,
        paths: Vec<PathBuf>,
    ) -> Result<Vec<SessionLineageEntry>, String> {
        self.session_lineage_entries_from_paths_with_titles(paths, true)
    }

    fn session_lineage_entries_from_paths_with_titles(
        &self,
        paths: Vec<PathBuf>,
        include_titles: bool,
    ) -> Result<Vec<SessionLineageEntry>, String> {
        let mut groups =
            HashMap::<String, Vec<(CodexSessionRecord, Option<RolloutHistoryBase>)>>::new();
        for path in paths {
            let summary = build_session_record_summary(&path, include_titles)?;
            let base = read_rollout_history_base(&path);
            groups
                .entry(summary.id.clone())
                .or_default()
                .push((summary, base));
        }
        let mut entries = Vec::with_capacity(groups.len());
        for (id, files) in groups {
            let inputs = files
                .iter()
                .map(|(summary, base)| SegmentInput {
                    path: PathBuf::from(&summary.path),
                    base: base.clone(),
                    file_len: summary.size_bytes,
                    updated_at: summary.updated_at,
                })
                .collect();
            let Some((lineage, _orphans)) = resolve_lineage(&id, inputs) else {
                continue;
            };
            let summary_for = |path: &Path| {
                files
                    .iter()
                    .find(|(summary, _)| Path::new(&summary.path) == path)
                    .map(|(summary, _)| summary)
            };
            let Some(first) = summary_for(&lineage.segments[0].path) else {
                continue;
            };
            let mut record = first.clone();
            if lineage.is_split() {
                let head = lineage.head();
                record.path = head.path.to_string_lossy().to_string();
                record.size_bytes = lineage.total_bytes();
                record.approximate_tokens =
                    usize::try_from(record.size_bytes.div_ceil(4)).unwrap_or(usize::MAX);
                record.updated_at = lineage.updated_at();
                // 首段没有可用标题（例如从 fork 起步）时退回链尾的标题。
                if record.title == file_stem(&lineage.segments[0].path) {
                    if let Some(head_summary) = summary_for(&head.path) {
                        if head_summary.title != file_stem(&head.path) {
                            record.title = head_summary.title.clone();
                        }
                    }
                }
            }
            entries.push(SessionLineageEntry { lineage, record });
        }
        Ok(entries)
    }

    fn find_session_lineage(&self, session_id: &str) -> Result<RolloutLineage, String> {
        self.session_lineage_entries()?
            .into_iter()
            .find(|entry| entry.record.id == session_id)
            .map(|entry| entry.lineage)
            .ok_or_else(|| format!("会话不存在: {}", session_id))
    }

    /// 只读场景（查看内容、搜索、统计）使用的路径：多段会话返回按 lineage 拼接的缓存文件。
    fn find_session_read_path(&self, session_id: &str) -> Result<PathBuf, String> {
        let lineage = self.find_session_lineage(session_id)?;
        materialize_lineage(&lineage, &self.lineage_cache_dir())
    }

    fn lineage_cache_dir(&self) -> PathBuf {
        switcher_root_dir()
            .join("session-lineage-cache")
            .join(short_hash(&self.codex_home.to_string_lossy()))
    }

    pub fn list_session_content(
        &self,
        session_id: &str,
        cursor: Option<u64>,
        limit: Option<usize>,
        direction: Option<&str>,
    ) -> Result<CodexSessionContentPage, String> {
        let session_id = normalize_required_session_id(session_id)?;
        let path = self.find_session_read_path(&session_id)?;
        let limit = limit.unwrap_or(20).clamp(1, 50);
        let direction = direction.unwrap_or("asc");
        let (cursor, turns, next_cursor) = match direction {
            "asc" => {
                let cursor = cursor.unwrap_or(0);
                let (turns, next_cursor) = read_session_turn_page_with_mode(
                    &path,
                    cursor,
                    limit,
                    SessionReadMode::Preview,
                )?;
                (cursor, turns, next_cursor)
            }
            "desc" => {
                let cursor = cursor.unwrap_or_else(|| {
                    fs::metadata(&path)
                        .map(|metadata| metadata.len())
                        .unwrap_or_default()
                });
                let (turns, next_cursor) = read_session_turn_page_desc(&path, cursor, limit)?;
                (cursor, turns, next_cursor)
            }
            _ => return Err("无效的会话内容排序方向".to_string()),
        };
        Ok(CodexSessionContentPage {
            session_id,
            cursor,
            next_cursor,
            turns: turns.into_iter().map(|turn| turn.public).collect(),
        })
    }

    pub fn get_session_asset(
        &self,
        session_id: &str,
        asset_id: &str,
    ) -> Result<CodexSessionAsset, String> {
        let session_id = normalize_required_session_id(session_id)?;
        let path = self.find_session_read_path(&session_id)?;
        read_session_asset(&path, asset_id)
    }

    pub fn delete_session_turn(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<CodexSessionTurnMutationResult, String> {
        let session_id = normalize_required_session_id(session_id)?;
        let turn_id = turn_id.trim();
        if turn_id.is_empty() {
            return Err("请选择要删除的对话轮次".to_string());
        }
        let path = self.find_session_path(&session_id)?;
        let before = session_file_fingerprint(&path)?;
        let (target_turn, has_open_turn) =
            self.find_mutable_session_turn(&session_id, &path, turn_id)?;
        if has_open_turn {
            return Err("该会话仍在生成或写入内容，请等待当前对话结束后再删除".to_string());
        }
        if !target_turn.complete {
            return Err("未完成的对话轮次不能删除".to_string());
        }

        let tmp_path = rewrite_session_without_turn(&path, &target_turn)?;
        if session_file_fingerprint(&path)? != before {
            let _ = fs::remove_file(&tmp_path);
            return Err("会话在删除过程中发生了更新，本次操作已取消，请刷新后重试".to_string());
        }
        let backup_path = self.backup_session_file(&path, "turn-delete")?;
        if session_file_fingerprint(&path)? != before {
            let _ = fs::remove_file(&tmp_path);
            let _ = fs::remove_file(&backup_path);
            return Err("会话在备份过程中发生了更新，本次操作已取消，请刷新后重试".to_string());
        }
        replace_file_atomic(&path, &tmp_path)
            .map_err(|error| format!("写入删除后的会话失败: {}", error))?;
        let after_len = fs::metadata(&path)
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        Ok(CodexSessionTurnMutationResult {
            session_id,
            deleted_turn_id: turn_id.to_string(),
            backup_id: backup_path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default()
                .to_string(),
            backup_path: backup_path.to_string_lossy().to_string(),
            removed_bytes: before.len.saturating_sub(after_len),
            warnings: Vec::new(),
        })
    }

    pub fn delete_session_messages(
        &self,
        session_id: &str,
        turn_id: &str,
        message_ids: &[String],
    ) -> Result<CodexSessionMessageMutationResult, String> {
        let session_id = normalize_required_session_id(session_id)?;
        let turn_id = turn_id.trim();
        if turn_id.is_empty() {
            return Err("请选择消息所在的对话轮次".to_string());
        }
        let message_ids = message_ids
            .iter()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect::<HashSet<_>>();
        if message_ids.is_empty() {
            return Err("请选择要删除的消息".to_string());
        }

        let path = self.find_session_path(&session_id)?;
        let before = session_file_fingerprint(&path)?;
        let (target_turn, has_open_turn) =
            self.find_mutable_session_turn(&session_id, &path, turn_id)?;
        if has_open_turn {
            return Err("该会话仍在生成或写入内容，请等待当前对话结束后再删除".to_string());
        }
        if !target_turn.complete {
            return Err("未完成的对话轮次不能删除消息".to_string());
        }
        let plan = build_message_deletion_plan(&path, &target_turn, &message_ids)?;
        let tmp_path = rewrite_session_without_messages(&path, &plan)?;
        if session_file_fingerprint(&path)? != before {
            let _ = fs::remove_file(&tmp_path);
            return Err("会话在删除过程中发生了更新，本次操作已取消，请刷新后重试".to_string());
        }
        let backup_path = self.backup_session_file(&path, "message-delete")?;
        if session_file_fingerprint(&path)? != before {
            let _ = fs::remove_file(&tmp_path);
            let _ = fs::remove_file(&backup_path);
            return Err("会话在备份过程中发生了更新，本次操作已取消，请刷新后重试".to_string());
        }
        replace_file_atomic(&path, &tmp_path)
            .map_err(|error| format!("写入删除后的会话失败: {}", error))?;
        let after_len = fs::metadata(&path)
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        Ok(CodexSessionMessageMutationResult {
            session_id,
            deleted_message_ids: plan.message_ids,
            backup_id: backup_path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default()
                .to_string(),
            backup_path: backup_path.to_string_lossy().to_string(),
            removed_bytes: before.len.saturating_sub(after_len),
            warnings: Vec::new(),
        })
    }

    pub fn restore_session_turn_backup(
        &self,
        session_id: &str,
        backup_id: &str,
    ) -> Result<CodexSessionMutationResult, String> {
        let session_id = normalize_required_session_id(session_id)?;
        let path = self.find_session_path(&session_id)?;
        let backup_path = self.validated_turn_backup_path(&path, backup_id)?;
        if session_has_open_turn(&path)? {
            return Err("该会话仍在生成或写入内容，请等待当前对话结束后再恢复".to_string());
        }
        let before = session_file_fingerprint(&path)?;
        let rollback_path = self.backup_session_file(&path, "before-restore")?;
        if let Err(error) = restore_session_file_if_unchanged(&path, &backup_path, before) {
            let _ = fs::remove_file(&rollback_path);
            return Err(error);
        }
        let title = self
            .read_session_titles()
            .get(session_id.as_str())
            .cloned()
            .unwrap_or_else(|| file_stem(&path));
        Ok(CodexSessionMutationResult {
            session_id,
            title,
            project_path: None,
            backup_path: Some(rollback_path.to_string_lossy().to_string()),
            warnings: Vec::new(),
        })
    }

    pub fn copy_session_to_store(
        &self,
        target_store: &SessionStore,
        source_session_id: &str,
        copy_suffix: &str,
        target_project_path: &str,
    ) -> Result<CodexSessionMutationResult, String> {
        let source_session_id = source_session_id.trim();
        if source_session_id.is_empty() {
            return Err("源会话不能为空".to_string());
        }
        let target_project_path = normalize_copy_target_directory(target_project_path)?;
        let sessions = self.list_sessions(None, None)?;
        let source = sessions
            .iter()
            .find(|session| session.id == source_session_id)
            .ok_or_else(|| format!("源会话不存在: {}", source_session_id))?;
        if self.codex_home == target_store.codex_home
            && same_existing_directory(&source.project_path, &target_project_path)
        {
            return Err("目标工作目录不能与源会话目录相同，请选择其他目录".to_string());
        }
        let source_path = Path::new(&source.path);
        if !source_path.is_file() {
            return Err(format!("源会话文件不存在: {}", source_path.display()));
        }
        if session_has_open_turn(source_path)? {
            return Err("源会话仍在生成或写入内容，请等待当前对话结束后再复制".to_string());
        }
        let source_history_mode = rollout_history_mode(source_path);
        let target_session_paths_before_fork = collect_jsonl_files(&target_store.sessions_dir())?
            .into_iter()
            .collect::<HashSet<_>>();

        let target_provider = target_store.read_target_provider()?;
        let staged = target_store.stage_fork_source(
            &self.codex_home,
            source,
            source_path,
            &target_project_path,
            &target_provider,
        )?;
        let title = copied_session_title(&source.title, copy_suffix);
        if source_history_mode == "paginated" {
            if let Err(error) = target_store.copy_staged_history_projection(self, &staged) {
                let cleanup_error = target_store.cleanup_staged_fork_source(&staged).err();
                return Err(match cleanup_error {
                    Some(cleanup_error) => {
                        format!("生成副本分页历史索引失败: {error}；清理失败: {cleanup_error}")
                    }
                    None => format!("生成副本分页历史索引失败: {error}"),
                });
            }
            return Ok(target_store.finalize_copied_session(
                staged.session.id,
                title,
                target_project_path,
                target_provider,
                Vec::new(),
            ));
        }
        let fork_result = run_codex_thread_fork(
            &target_store.codex_home,
            &staged.session,
            &target_project_path,
            &target_provider,
        );
        let fork = match fork_result {
            Ok(fork) => fork,
            Err(fork_error) => match target_store.cleanup_staged_fork_source(&staged) {
                Ok(()) => return Err(fork_error),
                Err(cleanup_error) => {
                    return Err(format!(
                        "{fork_error}；同时清理临时复制数据失败: {cleanup_error}"
                    ));
                }
            },
        };
        let (validation, should_cleanup_created_fork) =
            if fork.session_id == source.id || fork.session_id == staged.session.id {
                (
                    Err("Codex 返回了已有会话 ID，未能创建独立副本".to_string()),
                    false,
                )
            } else if !fork_history_modes_are_compatible(source_history_mode, &fork.history_mode) {
                (
                    Err(format!(
                        "Codex 创建的副本历史模式不兼容（源会话: {source_history_mode}，副本: {}）",
                        fork.history_mode
                    )),
                    true,
                )
            } else if !same_existing_directory(&fork.project_path, &target_project_path) {
                (
                    Err(format!(
                        "Codex 创建的副本未归属目标目录（实际目录: {}），本次操作未完成",
                        fork.project_path
                    )),
                    true,
                )
            } else {
                (Ok(()), false)
            };
        if let Err(validation_error) = validation {
            let cleanup_fork_error = should_cleanup_created_fork
                .then(|| {
                    target_store
                        .cleanup_created_fork(&fork.session_id, &target_session_paths_before_fork)
                        .err()
                })
                .flatten();
            let cleanup_staged_error = target_store.cleanup_staged_fork_source(&staged).err();
            return Err(format_copy_validation_failure(
                &validation_error,
                should_cleanup_created_fork,
                cleanup_fork_error.as_deref(),
                cleanup_staged_error.as_deref(),
            ));
        }

        let mut warnings = Vec::new();
        if let Err(error) = target_store.archive_staged_fork_source(&staged) {
            warnings.push(format!("隐藏副本历史底稿失败: {error}"));
        }
        Ok(target_store.finalize_copied_session(
            fork.session_id,
            title,
            target_project_path,
            target_provider,
            warnings,
        ))
    }

    fn finalize_copied_session(
        &self,
        session_id: String,
        title: String,
        target_project_path: String,
        target_provider: String,
        mut warnings: Vec<String>,
    ) -> CodexSessionMutationResult {
        if let Err(error) = self.write_session_title(&session_id, &title) {
            warnings.push(error);
        }
        if let Err(error) = self.update_sqlite_session_title(&session_id, &title) {
            warnings.push(error);
        }
        if let Err(error) = self.update_sqlite_session_cwd(&session_id, &target_project_path) {
            warnings.push(error);
        }
        if let Err(error) = self.repair_visibility_with_options(
            Some("quick"),
            Some(target_provider),
            None,
            None,
            Some(vec![session_id.clone()]),
        ) {
            warnings.push(format!("副本已创建，但同步 Codex 侧栏失败: {error}"));
        }

        CodexSessionMutationResult {
            session_id,
            title,
            project_path: Some(target_project_path),
            backup_path: None,
            warnings,
        }
    }

    fn stage_fork_source(
        &self,
        source_codex_home: &Path,
        source: &CodexSessionRecord,
        source_path: &Path,
        target_project_path: &str,
        target_provider: &str,
    ) -> Result<StagedForkSource, String> {
        let source_before = session_file_fingerprint(source_path)?;
        let created_at = chrono::Utc::now();
        let staged_session_id = new_session_id();
        let staged_path =
            new_session_rollout_path(&self.sessions_dir(), &staged_session_id, created_at);
        let projection = create_staged_fork_rollout(
            source_codex_home,
            source_path,
            &staged_path,
            &staged_session_id,
            target_project_path,
            target_provider,
            created_at,
        )?;
        if session_file_fingerprint(source_path)? != source_before {
            let _ = fs::remove_file(&staged_path);
            return Err("源会话在复制准备期间发生了更新，本次操作已取消，请刷新后重试".to_string());
        }

        let staged_session = CodexSessionRecord {
            id: staged_session_id,
            title: source.title.clone(),
            project_name: project_name_for_path(target_project_path)
                .unwrap_or_else(|| target_project_path.to_string()),
            project_path: target_project_path.to_string(),
            path: staged_path.to_string_lossy().to_string(),
            updated_at: created_at.timestamp(),
            message_count: Some(0),
            char_count: Some(0),
            approximate_tokens: 0,
            size_bytes: fs::metadata(&staged_path)
                .map(|metadata| metadata.len())
                .unwrap_or_default(),
        };
        let staged = StagedForkSource {
            session: staged_session,
            path: staged_path,
            projection,
        };
        if let Err(error) = self.register_staged_fork_source(&staged, target_provider) {
            let cleanup_error = self.cleanup_staged_fork_source(&staged).err();
            return Err(match cleanup_error {
                Some(cleanup_error) => {
                    format!("准备临时会话索引失败: {error}；清理失败: {cleanup_error}")
                }
                None => format!("准备临时会话索引失败: {error}"),
            });
        }
        Ok(staged)
    }

    fn register_staged_fork_source(
        &self,
        staged: &StagedForkSource,
        target_provider: &str,
    ) -> Result<(), String> {
        let record = SessionRepairRecord {
            id: staged.session.id.clone(),
            title: staged.session.title.clone(),
            path: staged.path.clone(),
            updated_at: staged.session.updated_at,
        };
        let mut registered = false;
        for db_path in self.sqlite_candidate_paths() {
            if sqlite_register_session_row(&db_path, target_provider, &record)? {
                registered = true;
            }
        }
        if !registered {
            return Err("目标实例缺少可写的 Codex thread store，无法创建分页会话副本".to_string());
        }
        Ok(())
    }

    fn copy_staged_history_projection(
        &self,
        source_store: &SessionStore,
        staged: &StagedForkSource,
    ) -> Result<(), String> {
        let global_positions = staged
            .projection
            .positions
            .values()
            .flat_map(|positions| {
                positions
                    .iter()
                    .map(|(ordinal, position)| (*ordinal, *position))
            })
            .collect::<HashMap<_, _>>();
        let mut items = HashMap::<(String, String), CopiedProjectionItem>::new();
        let mut turns = HashMap::<String, CopiedProjectionTurn>::new();
        for db_path in source_store.thread_history_db_paths() {
            let connection = Connection::open(&db_path).map_err(|error| {
                format!(
                    "打开源会话分页历史数据库失败 ({}): {error}",
                    db_path.display()
                )
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置源会话分页历史数据库等待时间失败: {error}"))?;
            let item_columns = sqlite_table_columns_with_connection(&connection, "thread_items")?;
            let turn_columns = sqlite_table_columns_with_connection(&connection, "thread_turns")?;
            let required_item_columns = [
                "thread_id",
                "turn_id",
                "item_id",
                "rollout_ordinal",
                "updated_at_ordinal",
                "created_at_ms",
                "item_type",
                "item_json",
            ];
            let required_turn_columns = [
                "thread_id",
                "turn_id",
                "rollout_ordinal",
                "status",
                "error_json",
                "started_at",
                "completed_at",
                "duration_ms",
                "first_user_item_id",
                "final_agent_item_id",
                "rollout_byte_offset",
                "rollout_end_ordinal",
                "rollout_end_byte_offset",
            ];
            if !required_item_columns
                .iter()
                .all(|column| item_columns.contains(*column))
                || !required_turn_columns
                    .iter()
                    .all(|column| turn_columns.contains(*column))
            {
                continue;
            }
            for (physical_id, positions) in &staged.projection.positions {
                let mut item_statement = connection
                    .prepare(
                        "SELECT turn_id, item_id, rollout_ordinal, updated_at_ordinal, \
                         created_at_ms, item_type, item_json FROM thread_items \
                         WHERE thread_id = ?1 ORDER BY rollout_ordinal",
                    )
                    .map_err(|error| format!("读取源会话分页项目失败: {error}"))?;
                let item_rows = item_statement
                    .query_map(params![physical_id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, String>(6)?,
                        ))
                    })
                    .map_err(|error| format!("查询源会话分页项目失败: {error}"))?;
                for row in item_rows {
                    let (
                        turn_id,
                        item_id,
                        rollout_ordinal,
                        updated_at_ordinal,
                        created_at_ms,
                        item_type,
                        item_json,
                    ) = row.map_err(|error| format!("解析源会话分页项目失败: {error}"))?;
                    let Some(position) = u64::try_from(rollout_ordinal).ok().and_then(|ordinal| {
                        positions
                            .get(&ordinal)
                            .or_else(|| global_positions.get(&ordinal))
                    }) else {
                        continue;
                    };
                    let updated_at_ordinal = u64::try_from(updated_at_ordinal)
                        .ok()
                        .and_then(|ordinal| {
                            positions
                                .get(&ordinal)
                                .or_else(|| global_positions.get(&ordinal))
                        })
                        .unwrap_or(position)
                        .ordinal;
                    items.insert(
                        (turn_id.clone(), item_id.clone()),
                        CopiedProjectionItem {
                            turn_id,
                            item_id,
                            rollout_ordinal: i64::try_from(position.ordinal)
                                .map_err(|_| "副本分页项目 ordinal 超出范围".to_string())?,
                            updated_at_ordinal: i64::try_from(updated_at_ordinal)
                                .map_err(|_| "副本分页项目更新 ordinal 超出范围".to_string())?,
                            created_at_ms,
                            item_type,
                            item_json,
                        },
                    );
                }

                let mut turn_statement = connection
                    .prepare(
                        "SELECT turn_id, rollout_ordinal, status, error_json, started_at, \
                         completed_at, duration_ms, first_user_item_id, final_agent_item_id, \
                         rollout_end_ordinal FROM thread_turns WHERE thread_id = ?1 \
                         ORDER BY rollout_ordinal",
                    )
                    .map_err(|error| format!("读取源会话分页轮次失败: {error}"))?;
                let turn_rows = turn_statement
                    .query_map(params![physical_id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<i64>>(4)?,
                            row.get::<_, Option<i64>>(5)?,
                            row.get::<_, Option<i64>>(6)?,
                            row.get::<_, Option<String>>(7)?,
                            row.get::<_, Option<String>>(8)?,
                            row.get::<_, Option<i64>>(9)?,
                        ))
                    })
                    .map_err(|error| format!("查询源会话分页轮次失败: {error}"))?;
                for row in turn_rows {
                    let (
                        turn_id,
                        rollout_ordinal,
                        status,
                        error_json,
                        started_at,
                        completed_at,
                        duration_ms,
                        first_user_item_id,
                        final_agent_item_id,
                        rollout_end_ordinal,
                    ) = row.map_err(|error| format!("解析源会话分页轮次失败: {error}"))?;
                    let Some(start) = u64::try_from(rollout_ordinal).ok().and_then(|ordinal| {
                        positions
                            .get(&ordinal)
                            .or_else(|| global_positions.get(&ordinal))
                    }) else {
                        continue;
                    };
                    let end = rollout_end_ordinal
                        .and_then(|ordinal| u64::try_from(ordinal).ok())
                        .and_then(|ordinal| {
                            positions
                                .get(&ordinal)
                                .or_else(|| global_positions.get(&ordinal))
                        });
                    turns.insert(
                        turn_id.clone(),
                        CopiedProjectionTurn {
                            turn_id,
                            rollout_ordinal: i64::try_from(start.ordinal)
                                .map_err(|_| "副本分页轮次 ordinal 超出范围".to_string())?,
                            status,
                            error_json,
                            started_at,
                            completed_at,
                            duration_ms,
                            first_user_item_id,
                            final_agent_item_id,
                            rollout_byte_offset: i64::try_from(start.start_byte_offset)
                                .map_err(|_| "副本分页轮次偏移超出范围".to_string())?,
                            rollout_end_ordinal: end
                                .map(|position| i64::try_from(position.ordinal))
                                .transpose()
                                .map_err(|_| "副本分页轮次结束 ordinal 超出范围".to_string())?,
                            rollout_end_byte_offset: end
                                .map(|position| i64::try_from(position.end_byte_offset))
                                .transpose()
                                .map_err(|_| "副本分页轮次结束偏移超出范围".to_string())?,
                        },
                    );
                }
            }
        }
        if items.is_empty() || turns.is_empty() {
            return Err("源会话缺少可复制的分页历史投影，请先修复源会话可见性".to_string());
        }

        let mut projected = false;
        for db_path in self.thread_history_db_paths() {
            let mut connection = Connection::open(&db_path).map_err(|error| {
                format!(
                    "打开目标会话分页历史数据库失败 ({}): {error}",
                    db_path.display()
                )
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置目标会话分页历史数据库等待时间失败: {error}"))?;
            let item_columns = sqlite_table_columns_with_connection(&connection, "thread_items")?;
            let turn_columns = sqlite_table_columns_with_connection(&connection, "thread_turns")?;
            let projection_columns = sqlite_table_columns_with_connection(
                &connection,
                "thread_history_projection_state",
            )?;
            if ![
                "thread_id",
                "turn_id",
                "item_id",
                "rollout_ordinal",
                "updated_at_ordinal",
                "created_at_ms",
                "item_type",
                "item_json",
            ]
            .iter()
            .all(|column| item_columns.contains(*column))
                || ![
                    "thread_id",
                    "turn_id",
                    "rollout_ordinal",
                    "status",
                    "error_json",
                    "started_at",
                    "completed_at",
                    "duration_ms",
                    "first_user_item_id",
                    "final_agent_item_id",
                    "rollout_byte_offset",
                    "rollout_end_ordinal",
                    "rollout_end_byte_offset",
                ]
                .iter()
                .all(|column| turn_columns.contains(*column))
                || ![
                    "thread_id",
                    "next_rollout_byte_offset",
                    "next_rollout_ordinal",
                ]
                .iter()
                .all(|column| projection_columns.contains(*column))
            {
                continue;
            }
            let transaction = connection
                .transaction()
                .map_err(|error| format!("开启副本分页历史写入事务失败: {error}"))?;
            for table in [
                "thread_items",
                "thread_turns",
                "thread_history_projection_state",
            ] {
                transaction
                    .execute(
                        &format!("DELETE FROM {table} WHERE thread_id = ?1"),
                        params![staged.session.id],
                    )
                    .map_err(|error| format!("清理副本分页历史旧记录失败 ({table}): {error}"))?;
            }
            for item in items.values() {
                transaction
                    .execute(
                        "INSERT INTO thread_items (thread_id, turn_id, item_id, \
                         rollout_ordinal, updated_at_ordinal, created_at_ms, item_type, item_json) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![
                            staged.session.id,
                            item.turn_id,
                            item.item_id,
                            item.rollout_ordinal,
                            item.updated_at_ordinal,
                            item.created_at_ms,
                            item.item_type,
                            item.item_json,
                        ],
                    )
                    .map_err(|error| format!("写入副本分页项目失败: {error}"))?;
            }
            for turn in turns.values() {
                transaction
                    .execute(
                        "INSERT INTO thread_turns (thread_id, turn_id, rollout_ordinal, \
                         rollout_byte_offset, rollout_end_ordinal, rollout_end_byte_offset, \
                         status, error_json, started_at, completed_at, duration_ms, \
                         first_user_item_id, final_agent_item_id) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                        params![
                            staged.session.id,
                            turn.turn_id,
                            turn.rollout_ordinal,
                            turn.rollout_byte_offset,
                            turn.rollout_end_ordinal,
                            turn.rollout_end_byte_offset,
                            turn.status,
                            turn.error_json,
                            turn.started_at,
                            turn.completed_at,
                            turn.duration_ms,
                            turn.first_user_item_id,
                            turn.final_agent_item_id,
                        ],
                    )
                    .map_err(|error| format!("写入副本分页轮次失败: {error}"))?;
            }
            transaction
                .execute(
                    "INSERT INTO thread_history_projection_state \
                     (thread_id, next_rollout_byte_offset, next_rollout_ordinal) \
                     VALUES (?1, ?2, ?3)",
                    params![
                        staged.session.id,
                        i64::try_from(staged.projection.next_byte_offset)
                            .map_err(|_| "副本分页历史文件偏移超出范围".to_string())?,
                        i64::try_from(staged.projection.next_ordinal)
                            .map_err(|_| "副本分页历史 ordinal 超出范围".to_string())?,
                    ],
                )
                .map_err(|error| format!("写入副本分页历史状态失败: {error}"))?;
            transaction
                .commit()
                .map_err(|error| format!("提交副本分页历史写入事务失败: {error}"))?;
            projected = true;
        }
        if !projected {
            return Err("目标实例缺少兼容的 Codex 分页历史数据库".to_string());
        }
        Ok(())
    }

    fn cleanup_staged_fork_source(&self, staged: &StagedForkSource) -> Result<(), String> {
        let mut failures = Vec::new();
        for db_path in self.staged_thread_cleanup_db_paths() {
            if let Err(error) = remove_staged_thread_rows(&db_path, &staged.session.id) {
                failures.push(error);
            }
        }
        if let Err(error) = fs::remove_file(&staged.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                failures.push(format!(
                    "删除临时会话文件失败 ({}): {error}",
                    staged.path.display()
                ));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("；"))
        }
    }

    fn cleanup_created_fork(
        &self,
        session_id: &str,
        session_paths_before_fork: &HashSet<PathBuf>,
    ) -> Result<(), String> {
        let path = self
            .find_session_path(session_id)
            .map_err(|error| format!("无法确认未通过校验的副本文件，已停止自动回滚: {error}"))?;
        if session_paths_before_fork.contains(&path) {
            return Err(format!(
                "副本 ID 指向复制前已存在的会话，已停止自动回滚: {}",
                path.display()
            ));
        }

        let mut failures = Vec::new();
        for db_path in self.staged_thread_cleanup_db_paths() {
            if let Err(error) = remove_staged_thread_rows(&db_path, session_id) {
                failures.push(error);
            }
        }
        if let Err(error) = fs::remove_file(&path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                failures.push(format!(
                    "删除未通过校验的副本失败 ({}): {error}",
                    path.display()
                ));
            }
        }
        if let Err(error) = self.remove_session_index_entries(&[session_id.to_string()]) {
            failures.push(error);
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("；"))
        }
    }

    fn archive_staged_fork_source(&self, staged: &StagedForkSource) -> Result<(), String> {
        let file_name = staged
            .path
            .file_name()
            .ok_or_else(|| "无法定位副本历史底稿文件名".to_string())?;
        let archived_path = self.codex_home.join("archived_sessions").join(file_name);
        fs::create_dir_all(
            archived_path
                .parent()
                .ok_or_else(|| "无法定位副本历史底稿目录".to_string())?,
        )
        .map_err(|error| format!("创建副本历史底稿目录失败: {error}"))?;
        fs::rename(&staged.path, &archived_path).map_err(|error| {
            format!(
                "归档副本历史底稿失败 ({} -> {}): {error}",
                staged.path.display(),
                archived_path.display()
            )
        })?;

        let mut failures = Vec::new();
        for db_path in self.sqlite_candidate_paths() {
            if let Err(error) =
                archive_staged_thread_row(&db_path, &staged.session.id, &archived_path)
            {
                failures.push(error);
            }
        }
        if let Err(error) =
            self.remove_session_index_entries(std::slice::from_ref(&staged.session.id))
        {
            failures.push(error);
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("；"))
        }
    }

    #[cfg(test)]
    pub fn copy_session_history(
        &self,
        source_session_id: &str,
        copy_suffix: &str,
    ) -> Result<CodexSessionMutationResult, String> {
        let source_session_id = source_session_id.trim();
        if source_session_id.is_empty() {
            return Err("源会话不能为空".to_string());
        }

        let sessions = self.list_sessions(None, None)?;
        let source = sessions
            .iter()
            .find(|session| session.id == source_session_id)
            .ok_or_else(|| format!("源会话不存在: {}", source_session_id))?;
        let source_path = Path::new(&source.path);
        if session_has_open_turn(source_path)? {
            return Err("源会话仍在生成或写入内容，请等待当前对话结束后再复制".to_string());
        }
        let source_before = session_file_fingerprint(source_path)?;
        let source_content = fs::read_to_string(source_path)
            .map_err(|error| format!("读取源会话失败: {}", error))?;
        if session_file_fingerprint(source_path)? != source_before {
            return Err("源会话在读取期间发生了更新，本次操作已取消，请刷新后重试".to_string());
        }

        let target_provider = self.read_target_provider()?;
        let created_at = chrono::Utc::now();
        let target_session_id = new_session_id();
        let target_meta = copied_session_meta(
            &source_content,
            &target_session_id,
            &target_provider,
            created_at,
        )?;
        let next_content = copy_history_onto_target(&source_content, &target_meta)?;
        if session_file_fingerprint(source_path)? != source_before {
            return Err("源会话在复制准备期间发生了更新，本次操作已取消，请刷新后重试".to_string());
        }
        let target_path =
            new_session_rollout_path(&self.sessions_dir(), &target_session_id, created_at);
        create_new_session_file(&target_path, next_content.as_bytes())?;

        let mut warnings = Vec::new();
        if let Err(error) = self.repair_visibility_with_options(
            Some("deep"),
            Some(target_provider),
            None,
            None,
            Some(vec![target_session_id.clone()]),
        ) {
            warnings.push(format!("新会话已创建，但同步 Codex 索引失败: {error}"));
        }
        let title = copied_session_title(&source.title, copy_suffix);
        if let Err(error) = self.write_session_title(&target_session_id, &title) {
            warnings.push(error);
        }
        if let Err(error) = self.update_sqlite_session_title(&target_session_id, &title) {
            warnings.push(error);
        }

        Ok(CodexSessionMutationResult {
            session_id: target_session_id,
            title,
            project_path: Some(source.project_path.clone()),
            backup_path: None,
            warnings,
        })
    }

    pub fn rename_session(
        &self,
        session_id: &str,
        title: &str,
    ) -> Result<CodexSessionMutationResult, String> {
        let session_id = session_id.trim();
        let title = normalize_custom_session_title(title)?;
        if session_id.is_empty() {
            return Err("会话不能为空".to_string());
        }
        if !self
            .list_sessions(None, None)?
            .iter()
            .any(|session| session.id == session_id)
        {
            return Err(format!("会话不存在: {}", session_id));
        }

        self.write_session_title(session_id, &title)?;
        let mut warnings = Vec::new();
        if let Err(error) = self.update_sqlite_session_title(session_id, &title) {
            warnings.push(error);
        }
        Ok(CodexSessionMutationResult {
            session_id: session_id.to_string(),
            title,
            project_path: None,
            backup_path: None,
            warnings,
        })
    }

    pub fn update_session_working_directory(
        &self,
        session_id: &str,
        project_path: &str,
    ) -> Result<CodexSessionMutationResult, String> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err("会话不能为空".to_string());
        }
        let project_path = project_path.trim();
        if project_path.is_empty() {
            return Err("工作目录不能为空".to_string());
        }
        let directory = PathBuf::from(project_path);
        if !directory.is_absolute() {
            return Err("工作目录必须使用绝对路径".to_string());
        }
        if !directory.is_dir() {
            return Err(format!(
                "工作目录不存在或不是文件夹: {}",
                directory.display()
            ));
        }
        let normalized_path = directory.to_string_lossy().to_string();

        let session = self
            .list_sessions(None, None)?
            .into_iter()
            .find(|session| session.id == session_id)
            .ok_or_else(|| format!("会话不存在: {}", session_id))?;
        let session_path = Path::new(&session.path);
        let content =
            fs::read_to_string(session_path).map_err(|error| format!("读取会话失败: {}", error))?;
        let next_content = rewrite_session_meta_cwd(&content, &normalized_path)?;
        let backup_path = if let Some(next_content) = next_content {
            let backup_path = self.backup_session_file(session_path, "cwd")?;
            write_bytes_atomic(session_path, next_content.as_bytes())
                .map_err(|error| format!("写入会话工作目录失败: {}", error))?;
            Some(backup_path.to_string_lossy().to_string())
        } else {
            None
        };

        let mut warnings = Vec::new();
        if let Err(error) = self.update_sqlite_session_cwd(session_id, &normalized_path) {
            warnings.push(error);
        }
        Ok(CodexSessionMutationResult {
            session_id: session_id.to_string(),
            title: session.title,
            project_path: Some(normalized_path),
            backup_path,
            warnings,
        })
    }

    pub fn token_stats(
        &self,
        session_ids: &[String],
    ) -> Result<Vec<CodexSessionTokenStats>, String> {
        let mut stats = Vec::with_capacity(session_ids.len());
        for session_id in session_ids {
            let Ok(path) = self.find_session_read_path(session_id) else {
                continue;
            };
            let char_count = count_session_characters(&path)?;
            stats.push(CodexSessionTokenStats {
                session_id: session_id.clone(),
                approximate_tokens: char_count.div_ceil(4),
                char_count,
            });
        }
        Ok(stats)
    }

    pub fn move_to_trash(
        &self,
        session_ids: &[String],
    ) -> Result<CodexSessionTrashSummary, String> {
        self.migrate_legacy_trash();
        let sessions = self.list_sessions(None, None)?;
        fs::create_dir_all(self.trash_dir())
            .map_err(|error| format!("创建回收站失败: {}", error))?;
        let mut moved_sessions = Vec::new();
        let mut failed = Vec::new();
        for session_id in session_ids {
            let Some(session) = sessions.iter().find(|item| &item.id == session_id) else {
                failed.push(format!("会话不存在: {}", session_id));
                continue;
            };
            let source = PathBuf::from(&session.path);
            let trash_path = self.trash_dir().join(format!("{}.jsonl", session.id));
            let metadata_path = self.trash_dir().join(format!("{}.json", session.id));
            match fs::rename(&source, &trash_path) {
                Ok(()) => {
                    let metadata = serde_json::json!({
                        "id": session.id,
                        "title": session.title,
                        "originalPath": session.path,
                        "trashPath": trash_path.to_string_lossy(),
                        "deletedAt": now_timestamp()
                    });
                    let metadata_content = serde_json::to_vec_pretty(&metadata)
                        .map_err(|error| format!("序列化回收站记录失败: {}", error))?;
                    if let Err(error) = write_bytes_atomic(&metadata_path, &metadata_content) {
                        let rollback = fs::rename(&trash_path, &source);
                        failed.push(match rollback {
                            Ok(()) => format!("写入回收站记录失败 {}: {}", session.id, error),
                            Err(rollback_error) => format!(
                                "写入回收站记录失败 {}: {}；同时回滚会话文件失败: {}",
                                session.id, error, rollback_error
                            ),
                        });
                        continue;
                    }
                    moved_sessions.push((session.clone(), trash_path, metadata_path));
                }
                Err(error) => failed.push(format!("移动失败 {}: {}", session.id, error)),
            }
        }
        if !moved_sessions.is_empty() {
            let moved_ids = moved_sessions
                .iter()
                .map(|(session, _, _)| session.id.clone())
                .collect::<Vec<_>>();
            if let Err(error) = self.hide_sessions_from_codex_indexes(&moved_ids) {
                let mut rolled_back_ids = Vec::new();
                let mut rollback_failures = Vec::new();
                for (session, trash_path, metadata_path) in &moved_sessions {
                    match fs::rename(trash_path, &session.path) {
                        Ok(()) => {
                            let _ = fs::remove_file(metadata_path);
                            rolled_back_ids.push(session.id.clone());
                        }
                        Err(rollback_error) => {
                            rollback_failures.push(format!("{}: {}", session.id, rollback_error))
                        }
                    }
                }
                if !rolled_back_ids.is_empty() {
                    if let Err(repair_error) =
                        self.restore_sessions_to_codex_indexes(&rolled_back_ids)
                    {
                        rollback_failures.push(format!("恢复 Codex 索引失败: {}", repair_error));
                    }
                }
                failed.push(if rollback_failures.is_empty() {
                    format!("同步 Codex 会话列表失败，已回滚文件移动: {}", error)
                } else {
                    format!(
                        "同步 Codex 会话列表失败: {}；部分回滚失败: {}",
                        error,
                        rollback_failures.join("；")
                    )
                });
                moved_sessions.retain(|(_, trash_path, _)| trash_path.exists());
            }
        }
        Ok(CodexSessionTrashSummary {
            moved: moved_sessions.len(),
            restored: 0,
            purged: 0,
            failed,
        })
    }

    pub fn list_trashed(&self) -> Result<Vec<CodexTrashedSessionRecord>, String> {
        self.migrate_legacy_trash();
        let mut records = Vec::new();
        let mut seen = HashSet::new();
        for dir in self.trash_dirs() {
            for path in collect_json_files(&dir)? {
                let content = fs::read_to_string(&path)
                    .map_err(|error| format!("读取回收站失败 {}: {}", path.display(), error))?;
                let value: Value = serde_json::from_str(&content)
                    .map_err(|error| format!("解析回收站失败 {}: {}", path.display(), error))?;
                let id = read_string(&value, "id").unwrap_or_else(|| file_stem(&path));
                let stored_trash_path = read_string(&value, "trashPath").unwrap_or_default();
                let trash_path =
                    if stored_trash_path.is_empty() || !Path::new(&stored_trash_path).exists() {
                        path.with_extension("jsonl")
                    } else {
                        PathBuf::from(stored_trash_path)
                    };
                if !trash_path.is_file() {
                    continue;
                }
                if !seen.insert(id.clone()) {
                    continue;
                }
                records.push(CodexTrashedSessionRecord {
                    id,
                    title: read_string(&value, "title").unwrap_or_else(|| "未命名会话".to_string()),
                    original_path: read_string(&value, "originalPath").unwrap_or_default(),
                    trash_path: trash_path.to_string_lossy().to_string(),
                    deleted_at: value
                        .get("deletedAt")
                        .and_then(Value::as_i64)
                        .unwrap_or_default(),
                });
            }
        }
        records.sort_by_key(|record| std::cmp::Reverse(record.deleted_at));
        Ok(records)
    }

    pub fn restore_from_trash(
        &self,
        session_ids: &[String],
    ) -> Result<CodexSessionTrashSummary, String> {
        let trashed = self.list_trashed()?;
        let mut restored_ids = Vec::new();
        let mut failed = Vec::new();
        for session_id in session_ids {
            let Some(record) = trashed.iter().find(|item| &item.id == session_id) else {
                failed.push(format!("回收站中不存在: {}", session_id));
                continue;
            };
            let trash_path = PathBuf::from(&record.trash_path);
            let original_path = PathBuf::from(&record.original_path);
            if let Some(parent) = original_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("创建恢复目录失败: {}", error))?;
            }
            match fs::rename(&trash_path, &original_path) {
                Ok(()) => {
                    let _ = fs::remove_file(trash_path.with_extension("json"));
                    restored_ids.push(session_id.clone());
                }
                Err(error) => failed.push(format!("恢复失败 {}: {}", session_id, error)),
            }
        }
        if !restored_ids.is_empty() {
            if let Err(error) = self.restore_sessions_to_codex_indexes(&restored_ids) {
                failed.push(format!(
                    "会话文件已恢复，但同步 Codex 会话列表失败: {}",
                    error
                ));
            }
        }
        Ok(CodexSessionTrashSummary {
            moved: 0,
            restored: restored_ids.len(),
            purged: 0,
            failed,
        })
    }

    /// 从回收站永久删除会话：同时移除会话文件与元数据，删除后不可恢复。
    pub fn purge_from_trash(
        &self,
        session_ids: &[String],
    ) -> Result<CodexSessionTrashSummary, String> {
        let trashed = self.list_trashed()?;
        let mut purged = 0;
        let mut failed = Vec::new();
        for session_id in session_ids {
            let Some(record) = trashed.iter().find(|item| &item.id == session_id) else {
                failed.push(format!("回收站中不存在: {}", session_id));
                continue;
            };
            let trash_path = PathBuf::from(&record.trash_path);
            // 只允许删除回收站目录内的文件，避免元数据被篡改后误删其他路径。
            if !self
                .trash_dirs()
                .iter()
                .any(|dir| trash_path.starts_with(dir))
            {
                failed.push(format!("回收站记录路径异常，已跳过: {}", session_id));
                continue;
            }
            match fs::remove_file(&trash_path) {
                Ok(()) => {
                    let _ = fs::remove_file(trash_path.with_extension("json"));
                    purged += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let _ = fs::remove_file(trash_path.with_extension("json"));
                    purged += 1;
                }
                Err(error) => failed.push(format!("删除失败 {}: {}", session_id, error)),
            }
        }
        Ok(CodexSessionTrashSummary {
            moved: 0,
            restored: 0,
            purged,
            failed,
        })
    }

    pub fn repair_visibility_with_options(
        &self,
        mode: Option<&str>,
        target_provider: Option<String>,
        target_instance_id: Option<String>,
        repair_instance_ids: Option<Vec<String>>,
        session_ids: Option<Vec<String>>,
    ) -> Result<CodexSessionVisibilityRepairSummary, String> {
        let recover_context = mode.is_some_and(|value| value.eq_ignore_ascii_case("context"));
        if recover_context
            && normalized_id_set(session_ids.clone()).is_none_or(|ids| ids.len() != 1)
        {
            return Err("恢复超限上下文必须明确选择一条会话".to_string());
        }
        if !should_repair_default_instance(target_instance_id, repair_instance_ids) {
            return Ok(CodexSessionVisibilityRepairSummary {
                scanned: 0,
                repaired: 0,
                instance_count: 0,
                mutated_instance_count: 0,
                changed_rollout_file_count: 0,
                updated_sqlite_row_count: 0,
                updated_sqlite_timestamp_row_count: 0,
                added_session_index_entry_count: 0,
                updated_session_index_entry_count: 0,
                updated_catalog_row_count: 0,
                verified_visible_session_count: 0,
                skipped_non_sidebar_session_count: 0,
                remaining_invisible_session_count: 0,
                created_local_project_count: 0,
                assigned_local_project_session_count: 0,
                verified_local_project_count: 0,
                skipped_local_project_session_count: 0,
                recreated_generated_image_count: 0,
                verified_generated_image_count: 0,
                invalid_generated_image_count: 0,
                reset_history_projection_count: 0,
                recovered_context_count: 0,
                desktop_reload_required: false,
                desktop_reload_performed: false,
                backup_dirs: Vec::new(),
                items: Vec::new(),
                warnings: Vec::new(),
                message: "没有匹配到需要修复的 Codex 实例".to_string(),
            });
        }
        let all_sessions = self.list_sessions(None, None)?;
        let selected_ids = normalized_id_set(session_ids);
        let sessions = if let Some(ids) = selected_ids.as_ref() {
            all_sessions
                .iter()
                .filter(|session| ids.contains(&session.id))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            all_sessions.clone()
        };
        let target_provider = target_provider
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or(self.read_target_provider()?);
        if recover_context && target_provider != "openai" {
            crate::api_model_settings::ensure_portable_tool_replay(&self.codex_home)?;
        }
        let repair_records = sessions
            .iter()
            .map(|session| SessionRepairRecord {
                id: session.id.clone(),
                title: session.title.clone(),
                path: PathBuf::from(&session.path),
                updated_at: session.updated_at,
            })
            .collect::<Vec<_>>();
        let deep = recover_context
            || mode
                .map(|value| value.eq_ignore_ascii_case("deep"))
                .unwrap_or(false);
        let _sqlite_backup_scope = SqliteBackupScope::enter();
        let protected_prefixes = self.protected_rollout_prefixes();
        self.preflight_visibility_databases()?;
        let rollout_outcome = self.repair_rollout_visibility_with_context(
            &target_provider,
            &repair_records,
            deep,
            &protected_prefixes,
            recover_context,
        )?;
        let recovered_context_count = rollout_outcome.recovered_contexts;
        let mut changed_rollout_files = rollout_outcome.changed;
        let mut rollout_backup_dirs = rollout_outcome.backup_dirs;
        let mut skipped_protected_ancestors = rollout_outcome.skipped_protected_ancestors;
        let mut repair_warnings = rollout_outcome.warnings;
        let rewritten_session_ids = rollout_outcome.changed_session_ids;
        let recovery_model = if recover_context {
            self.read_repair_model(&target_provider)?
        } else {
            None
        };
        let metadata_cache = repair_records
            .iter()
            .map(|session| (session.id.clone(), sqlite_metadata_for_session(session)))
            .collect::<HashMap<_, _>>();
        let (updated_rows, backup_dirs) = self.repair_sqlite_visibility_with_metadata(
            &target_provider,
            Some(&repair_records),
            recovery_model.as_deref(),
            Some(&metadata_cache),
        )?;
        let added_index_entries = if deep {
            self.repair_session_index(&repair_records)?
        } else {
            0
        };
        let catalog = self.repair_desktop_catalog_with_metadata(
            &target_provider,
            &repair_records,
            Some(&metadata_cache),
        )?;
        if !catalog.missing_ids.is_empty() {
            return Err(format!(
                "Codex 侧栏目录校验失败，仍有 {} 条主会话不可见：{}",
                catalog.missing_ids.len(),
                catalog.missing_ids.join(", ")
            ));
        }
        let projects =
            self.repair_desktop_projects_with_metadata(&repair_records, Some(&metadata_cache))?;
        let mut generated_images = self.repair_generated_images(&repair_records)?;
        let local_images = if deep {
            self.repair_local_image_attachments(&repair_records, &protected_prefixes)?
        } else {
            LocalImageRepairResult::default()
        };
        changed_rollout_files += local_images.changed_rollout_files;
        rollout_backup_dirs.extend(local_images.backup_dirs);
        generated_images.add(local_images.images);
        skipped_protected_ancestors.extend(local_images.skipped_protected_ancestors);
        skipped_protected_ancestors.sort();
        skipped_protected_ancestors.dedup();
        // 只要 rollout 文件被改写（ordinal 重排、删行、追加快照），Codex 之前记下的分页投影
        // 游标就不再对应文件内容，必须重建；deep 模式额外校对所有目标会话的投影。
        let mut changed_session_ids = local_images.changed_session_ids.clone();
        changed_session_ids.extend(rewritten_session_ids);
        if recover_context {
            let lineage_ids = repair_records
                .iter()
                .map(|record| record.id.clone())
                .collect();
            let (lineage_records, lineage_backups) = self.migrate_portable_lineage(
                &target_provider,
                recovery_model.as_deref(),
                Some(&lineage_ids),
            )?;
            changed_rollout_files += lineage_records.len();
            changed_session_ids.extend(lineage_records.iter().map(|record| record.id.clone()));
            rollout_backup_dirs.extend(lineage_backups);
        }
        if deep && selected_ids.is_some() {
            // Native resume rebuilds the active segment only. Clearing an unchanged
            // ancestor's valid projection hides inherited turns from the desktop.
            // Actually rewritten files remain forced above; stale ancestors are
            // still detected by the offset/ordinal/turn-count checks below.
            changed_session_ids.extend(
                repair_records
                    .iter()
                    .filter(|session| !protected_prefixes.contains_key(&session.id))
                    .map(|session| session.id.clone()),
            );
        }
        let projection_targets = if deep {
            repair_records.clone()
        } else {
            repair_records
                .iter()
                .filter(|session| changed_session_ids.contains(&session.id))
                .cloned()
                .collect::<Vec<_>>()
        };
        let (reset_history_projections, history_backup_dirs, projection_warnings) =
            if projection_targets.is_empty() {
                (0, Vec::new(), Vec::new())
            } else {
                self.reset_stale_thread_history_projections(
                    &projection_targets,
                    &changed_session_ids,
                )?
            };
        repair_warnings.extend(projection_warnings);
        let repaired = changed_rollout_files
            + updated_rows
            + added_index_entries
            + catalog.updated
            + projects.created
            + projects.updated_assignments
            + generated_images.recreated
            + reset_history_projections;
        let mut all_backup_dirs = rollout_backup_dirs;
        all_backup_dirs.extend(backup_dirs);
        all_backup_dirs.extend(history_backup_dirs);
        if let Some(backup_dir) = catalog.backup_dir.clone() {
            all_backup_dirs.push(backup_dir);
        }
        if let Some(backup_dir) = projects.backup_dir.clone() {
            all_backup_dirs.push(backup_dir);
        }
        all_backup_dirs.sort();
        all_backup_dirs.dedup();
        let repair_marker_path = visibility_repair_marker_path();
        if let Some(parent) = repair_marker_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("创建修复标记目录失败: {}", error))?;
        }
        fs::write(
            repair_marker_path,
            serde_json::to_string_pretty(&serde_json::json!({
                "scanned": sessions.len(),
                "repaired": repaired,
                "targetProvider": target_provider,
                "mode": if deep { "deep" } else { "quick" },
                "updatedCatalogRows": catalog.updated,
                "verifiedVisible": catalog.verified,
                "skippedNonSidebar": catalog.skipped,
                "remainingInvisible": catalog.missing_ids.len(),
                "createdLocalProjects": projects.created,
                "assignedLocalProjectSessions": projects.verified_assignments,
                "verifiedLocalProjects": projects.verified_projects,
                "skippedLocalProjectSessions": projects.skipped,
                "recreatedGeneratedImages": generated_images.recreated,
                "verifiedGeneratedImages": generated_images.verified,
                "invalidGeneratedImages": generated_images.invalid,
                "resetHistoryProjections": reset_history_projections,
                "skippedProtectedAncestors": skipped_protected_ancestors,
                "warnings": repair_warnings,
                "desktopReloadRequired": !sessions.is_empty(),
                "updatedAt": now_timestamp()
            }))
            .unwrap_or_default(),
        )
        .map_err(|error| format!("写入修复标记失败: {}", error))?;
        let protected_ancestor_note = if skipped_protected_ancestors.is_empty() {
            String::new()
        } else {
            format!(
                "；另有 {} 个会话是其他会话的副本来源，为保住副本历史未改写其文件（{}）",
                skipped_protected_ancestors.len(),
                skipped_protected_ancestors.join(", ")
            )
        };
        Ok(CodexSessionVisibilityRepairSummary {
            scanned: sessions.len(),
            repaired,
            instance_count: 1,
            mutated_instance_count: usize::from(repaired > 0),
            changed_rollout_file_count: changed_rollout_files,
            updated_sqlite_row_count: updated_rows,
            updated_sqlite_timestamp_row_count: 0,
            added_session_index_entry_count: added_index_entries,
            updated_session_index_entry_count: 0,
            updated_catalog_row_count: catalog.updated,
            verified_visible_session_count: catalog.verified,
            skipped_non_sidebar_session_count: catalog.skipped,
            remaining_invisible_session_count: catalog.missing_ids.len(),
            created_local_project_count: projects.created,
            assigned_local_project_session_count: projects.verified_assignments,
            verified_local_project_count: projects.verified_projects,
            skipped_local_project_session_count: projects.skipped,
            recreated_generated_image_count: generated_images.recreated,
            verified_generated_image_count: generated_images.verified,
            invalid_generated_image_count: generated_images.invalid,
            reset_history_projection_count: reset_history_projections,
            recovered_context_count,
            desktop_reload_required: !sessions.is_empty(),
            desktop_reload_performed: false,
            backup_dirs: all_backup_dirs.clone(),
            items: vec![CodexSessionVisibilityRepairItem {
                instance_id: "__default__".to_string(),
                instance_name: "默认实例".to_string(),
                target_provider: target_provider.clone(),
                changed_rollout_file_count: changed_rollout_files,
                updated_sqlite_row_count: updated_rows,
                updated_sqlite_timestamp_row_count: 0,
                added_session_index_entry_count: added_index_entries,
                updated_session_index_entry_count: 0,
                backup_dir: all_backup_dirs.first().cloned(),
                running: false,
            }],
            warnings: repair_warnings,
            message: format!(
                "已修复 Codex 会话、项目目录与图片：校正 {} 个会话文件，重置 {} 条分页历史投影，更新 {} 条线程记录，同步 {} 条侧栏目录，目录校验通过 {} 条；创建 {} 个本地项目，归组 {} 条会话，项目校验通过 {} 个，恢复 {} 张图片、校验 {} 张，跳过 {} 条非侧栏或无效目录会话{}；需要重载 ChatGPT/Codex 才会刷新当前侧栏",
                changed_rollout_files,
                reset_history_projections,
                updated_rows,
                catalog.updated,
                catalog.verified,
                projects.created,
                projects.verified_assignments,
                projects.verified_projects,
                generated_images.recreated,
                generated_images.verified,
                projects.skipped,
                protected_ancestor_note
            ),
        })
    }

    fn repair_desktop_catalog(
        &self,
        target_provider: &str,
        sessions: &[SessionRepairRecord],
    ) -> Result<DesktopCatalogRepairResult, String> {
        self.repair_desktop_catalog_with_metadata(target_provider, sessions, None)
    }

    fn repair_desktop_catalog_with_metadata(
        &self,
        target_provider: &str,
        sessions: &[SessionRepairRecord],
        metadata_cache: Option<&HashMap<String, SessionSqliteMetadata>>,
    ) -> Result<DesktopCatalogRepairResult, String> {
        let db_path = self.codex_home.join("sqlite").join("codex-dev.db");
        if !db_path.exists() || sessions.is_empty() {
            return Ok(DesktopCatalogRepairResult::default());
        }
        let mut connection = Connection::open(&db_path).map_err(|error| {
            format!("打开 Codex 侧栏目录失败 ({}): {}", db_path.display(), error)
        })?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|error| format!("设置 Codex 侧栏目录等待时间失败: {}", error))?;
        let columns = sqlite_table_columns_with_connection(&connection, "local_thread_catalog")?;
        let required = [
            "host_id",
            "thread_id",
            "display_title",
            "source_created_at",
            "source_updated_at",
            "cwd",
            "source_kind",
            "model_provider",
            "observation_sequence",
            "missing_candidate",
            "source_recency_at",
        ];
        if required.iter().any(|column| !columns.contains(*column)) {
            return Ok(DesktopCatalogRepairResult::default());
        }

        let mut eligible = Vec::new();
        let mut skipped = 0usize;
        for session in sessions {
            let metadata = metadata_cache
                .and_then(|cache| cache.get(&session.id))
                .cloned()
                .unwrap_or_else(|| sqlite_metadata_for_session(session));
            let Some(source_kind) = sidebar_source_kind(&metadata.source) else {
                skipped += 1;
                continue;
            };
            eligible.push((session, metadata, source_kind));
        }
        if eligible.is_empty() {
            return Ok(DesktopCatalogRepairResult {
                skipped,
                ..Default::default()
            });
        }

        let backup_dir = backup_sqlite_file(&db_path)?;
        let transaction = connection
            .transaction()
            .map_err(|error| format!("开启 Codex 侧栏目录事务失败: {}", error))?;
        let observation_sequence = transaction
            .query_row(
                "SELECT COALESCE(MAX(observation_sequence), 0) + 1 FROM local_thread_catalog",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| format!("读取 Codex 侧栏目录序号失败: {}", error))?;

        if sqlite_table_exists_with_connection(&transaction, "local_thread_catalog_hosts")? {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO local_thread_catalog_hosts (host_id, host_kind) VALUES ('local', 'local')",
                    [],
                )
                .map_err(|error| format!("登记 Codex 本地目录失败: {}", error))?;
        }

        let has_source_detail = columns.contains("source_detail");
        let has_git_branch = columns.contains("git_branch");
        let has_thread_source = columns.contains("thread_source");
        let has_pending_title = columns.contains("pending_observed_title");
        let mut updated = 0usize;
        for (session, metadata, source_kind) in &eligible {
            let mut names = vec![
                "host_id",
                "thread_id",
                "display_title",
                "source_created_at",
                "source_updated_at",
                "cwd",
                "source_kind",
                "model_provider",
                "observation_sequence",
                "missing_candidate",
                "source_recency_at",
            ];
            let mut placeholders = vec![
                "?1", "?2", "?3", "?4", "?5", "?6", "?7", "?8", "?9", "0", "?5",
            ];
            if has_source_detail {
                names.push("source_detail");
                placeholders.push("NULL");
            }
            if has_git_branch {
                names.push("git_branch");
                placeholders.push("NULL");
            }
            if has_thread_source {
                names.push("thread_source");
                placeholders.push("'user'");
            }
            if has_pending_title {
                names.push("pending_observed_title");
                placeholders.push("0");
            }
            let updates = names
                .iter()
                .filter(|name| **name != "host_id" && **name != "thread_id")
                .map(|name| format!("{name} = excluded.{name}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "INSERT INTO local_thread_catalog ({}) VALUES ({}) \
                 ON CONFLICT(host_id, thread_id) DO UPDATE SET {}",
                names.join(", "),
                placeholders.join(", "),
                updates
            );
            updated += transaction
                .execute(
                    &sql,
                    params![
                        "local",
                        session.id,
                        session.title,
                        metadata.created_at,
                        session.updated_at,
                        metadata.cwd,
                        source_kind,
                        target_provider,
                        observation_sequence,
                    ],
                )
                .map_err(|error| format!("同步 Codex 侧栏目录失败 ({}): {}", session.id, error))?;
        }

        if sqlite_table_exists_with_connection(&transaction, "local_thread_catalog_metadata")? {
            transaction
                .execute(
                    "INSERT INTO local_thread_catalog_metadata (id, catalog_revision) VALUES (1, 1) \
                     ON CONFLICT(id) DO UPDATE SET catalog_revision = catalog_revision + 1",
                    [],
                )
                .map_err(|error| format!("更新 Codex 侧栏目录版本失败: {}", error))?;
        }
        if sqlite_table_exists_with_connection(&transaction, "local_thread_catalog_sync_state")? {
            let sync_columns = sqlite_table_columns_with_connection(
                &transaction,
                "local_thread_catalog_sync_state",
            )?;
            if sync_columns.contains("host_id") && sync_columns.contains("observation_sequence") {
                transaction
                    .execute(
                        "INSERT INTO local_thread_catalog_sync_state (host_id, observation_sequence) VALUES ('local', ?1) \
                         ON CONFLICT(host_id) DO UPDATE SET observation_sequence = MAX(observation_sequence, excluded.observation_sequence)",
                        params![observation_sequence],
                    )
                    .map_err(|error| format!("更新 Codex 侧栏同步状态失败: {}", error))?;
            }
        }

        let mut missing_ids = Vec::new();
        for (session, _, _) in &eligible {
            let visible = transaction
                .query_row(
                    "SELECT COUNT(*) FROM local_thread_catalog \
                     WHERE host_id = 'local' AND thread_id = ?1 AND missing_candidate = 0",
                    params![session.id],
                    |row| row.get::<_, usize>(0),
                )
                .map_err(|error| format!("校验 Codex 侧栏目录失败: {}", error))?;
            if visible != 1 {
                missing_ids.push(session.id.clone());
            }
        }
        transaction
            .commit()
            .map_err(|error| format!("提交 Codex 侧栏目录修复失败: {}", error))?;
        Ok(DesktopCatalogRepairResult {
            updated,
            verified: eligible.len().saturating_sub(missing_ids.len()),
            skipped,
            missing_ids,
            backup_dir: Some(backup_dir),
        })
    }

    #[allow(dead_code)]
    fn repair_desktop_projects(
        &self,
        sessions: &[SessionRepairRecord],
    ) -> Result<DesktopProjectRepairResult, String> {
        self.repair_desktop_projects_with_metadata(sessions, None)
    }

    fn repair_desktop_projects_with_metadata(
        &self,
        sessions: &[SessionRepairRecord],
        metadata_cache: Option<&HashMap<String, SessionSqliteMetadata>>,
    ) -> Result<DesktopProjectRepairResult, String> {
        if sessions.is_empty() {
            return Ok(DesktopProjectRepairResult::default());
        }
        let mut candidates = Vec::new();
        let mut skipped = 0usize;
        for session in sessions {
            let owned_metadata;
            let metadata = match metadata_cache.and_then(|cache| cache.get(&session.id)) {
                Some(cached) => cached,
                None => {
                    owned_metadata = sqlite_metadata_for_session(session);
                    &owned_metadata
                }
            };
            if sidebar_source_kind(&metadata.source).is_none() {
                skipped += 1;
                continue;
            };
            let cwd = metadata.cwd.trim();
            if cwd.is_empty() || cwd == "/" || cwd == "~" || !Path::new(cwd).is_dir() {
                skipped += 1;
                continue;
            }
            candidates.push((session.id.clone(), cwd.to_string()));
        }
        if candidates.is_empty() {
            return Ok(DesktopProjectRepairResult {
                skipped,
                ..Default::default()
            });
        }

        let state_path = self.codex_home.join(".codex-global-state.json");
        let mut state = if state_path.is_file() {
            let bytes = fs::read(&state_path).map_err(|error| {
                format!(
                    "读取 Codex 项目状态失败 ({}): {}",
                    state_path.display(),
                    error
                )
            })?;
            serde_json::from_slice::<Value>(&bytes).map_err(|error| {
                format!(
                    "解析 Codex 项目状态失败 ({}): {}",
                    state_path.display(),
                    error
                )
            })?
        } else {
            serde_json::json!({})
        };
        // Recover saved project IDs and custom names before creating fallback
        // projects from rollout paths, then seed the destination snapshot below.
        self.merge_account_scoped_local_projects(&mut state)?;
        let state_object = state
            .as_object_mut()
            .ok_or_else(|| "Codex 项目状态不是 JSON 对象，已停止修复以避免覆盖".to_string())?;
        let local_projects = state_object
            .entry("local-projects".to_string())
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(|| "Codex local-projects 状态格式无效".to_string())?;
        let mut project_id_by_root = HashMap::new();
        for (project_id, project) in local_projects.iter() {
            let Some(root_paths) = project.get("rootPaths").and_then(Value::as_array) else {
                continue;
            };
            for root in root_paths.iter().filter_map(Value::as_str) {
                if !root.trim().is_empty() {
                    project_id_by_root
                        .entry(root.to_string())
                        .or_insert_with(|| project_id.clone());
                }
            }
        }

        let now_ms = now_timestamp().saturating_mul(1_000);
        let mut created = 0usize;
        for (_, cwd) in &candidates {
            if project_id_by_root.contains_key(cwd) {
                continue;
            }
            let mut project_id = desktop_project_id(cwd);
            let mut collision_index = 0usize;
            while local_projects.contains_key(&project_id) {
                collision_index += 1;
                project_id = desktop_project_id(&format!("{cwd}#{collision_index}"));
            }
            let name = project_name_for_path(cwd).unwrap_or_else(|| "Project".to_string());
            local_projects.insert(
                project_id.clone(),
                serde_json::json!({
                    "id": project_id,
                    "name": name,
                    "rootPaths": [cwd],
                    "createdAt": now_ms,
                    "updatedAt": now_ms
                }),
            );
            project_id_by_root.insert(cwd.clone(), project_id);
            created += 1;
        }

        // Different account snapshots can contain distinct projects for the same
        // root. Preserve valid saved assignments instead of picking an arbitrary ID.
        let known_project_ids = local_projects.keys().cloned().collect::<HashSet<_>>();
        let project_id_by_session = candidates
            .iter()
            .filter_map(|(session_id, cwd)| {
                let saved = state_object
                    .get("thread-project-assignments")
                    .and_then(|assignments| assignments.get(session_id))
                    .filter(|assignment| assignment["projectKind"].as_str() == Some("local"))
                    .and_then(|assignment| assignment["projectId"].as_str())
                    .filter(|project_id| known_project_ids.contains(*project_id));
                saved
                    .or_else(|| project_id_by_root.get(cwd).map(String::as_str))
                    .map(|project_id| (session_id.clone(), project_id.to_string()))
            })
            .collect::<HashMap<_, _>>();

        let mut project_order = state_object
            .get("project-order")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut ordered_project_ids = project_order
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<HashSet<_>>();
        for (session_id, _) in &candidates {
            let Some(project_id) = project_id_by_session.get(session_id) else {
                continue;
            };
            if ordered_project_ids.insert(project_id.clone()) {
                project_order.push(Value::String(project_id.clone()));
            }
        }
        state_object.insert("project-order".to_string(), Value::Array(project_order));

        let assignments = state_object
            .entry("thread-project-assignments".to_string())
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(|| "Codex thread-project-assignments 状态格式无效".to_string())?;
        let mut updated_assignments = 0usize;
        for (session_id, _) in &candidates {
            let Some(project_id) = project_id_by_session.get(session_id) else {
                continue;
            };
            let assignment = serde_json::json!({
                "projectKind": "local",
                "projectId": project_id
            });
            if assignments.get(session_id) != Some(&assignment) {
                assignments.insert(session_id.clone(), assignment);
                updated_assignments += 1;
            }
        }
        let verified_projects = candidates
            .iter()
            .map(|(_, cwd)| cwd)
            .collect::<HashSet<_>>()
            .into_iter()
            .filter(|cwd| project_id_by_root.contains_key(*cwd))
            .count();
        let verified_assignments = candidates
            .iter()
            .filter(|(session_id, _)| {
                let Some(project_id) = project_id_by_session.get(session_id) else {
                    return false;
                };
                assignments
                    .get(session_id)
                    .and_then(|assignment| assignment.get("projectId"))
                    .and_then(Value::as_str)
                    == Some(project_id.as_str())
            })
            .count();
        let assigned_ids = candidates
            .iter()
            .map(|(session_id, _)| session_id.as_str())
            .collect::<HashSet<_>>();
        if let Some(projectless) = state_object
            .get_mut("projectless-thread-ids")
            .and_then(Value::as_array_mut)
        {
            projectless.retain(|value| {
                value
                    .as_str()
                    .is_none_or(|session_id| !assigned_ids.contains(session_id))
            });
        }
        self.merge_account_scoped_local_projects(&mut state)?;
        let serialized = serde_json::to_vec(&state)
            .map_err(|error| format!("序列化 Codex 项目状态失败: {}", error))?;
        let backup_dir = if state_path.is_file() {
            let backup_dir = visibility_backup_dir();
            fs::create_dir_all(&backup_dir)
                .map_err(|error| format!("创建项目状态备份目录失败: {}", error))?;
            fs::copy(&state_path, backup_dir.join(".codex-global-state.json"))
                .map_err(|error| format!("备份 Codex 项目状态失败: {}", error))?;
            Some(backup_dir.to_string_lossy().to_string())
        } else {
            None
        };
        write_bytes_atomic(
            &state_path.with_file_name(".codex-global-state.json.bak"),
            &serialized,
        )
        .map_err(|error| format!("写入 Codex 项目状态备份失败: {}", error))?;
        write_bytes_atomic(&state_path, &serialized)
            .map_err(|error| format!("写入 Codex 项目状态失败: {}", error))?;

        Ok(DesktopProjectRepairResult {
            created,
            updated_assignments,
            verified_projects,
            verified_assignments,
            skipped,
            backup_dir,
        })
    }

    fn repair_generated_images(
        &self,
        sessions: &[SessionRepairRecord],
    ) -> Result<GeneratedImageRepairResult, String> {
        let mut result = GeneratedImageRepairResult::default();
        let mut handled = HashSet::new();
        for session in sessions {
            if !safe_generated_image_id(&session.id) {
                result.invalid += 1;
                continue;
            }
            let file = match fs::File::open(&session.path) {
                Ok(file) => file,
                Err(_) => continue,
            };
            for line in BufReader::with_capacity(64 * 1024, file).lines() {
                let line = match line {
                    Ok(line) => line,
                    Err(_) => continue,
                };
                if !line.contains("image_generation_end")
                    && !line.contains("image_generation_call")
                {
                    continue;
                }
                let Ok(header) = serde_json::from_str::<SessionRecordKind>(&line) else {
                    continue;
                };
                if !header.payload.is_some_and(|payload| {
                    matches!(
                        (header.kind.as_str(), payload.kind.as_str()),
                        ("event_msg", "image_generation_end")
                            | ("response_item", "image_generation_call")
                    )
                }) {
                    continue;
                }
                let value: Value = match serde_json::from_str(&line) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                let Some((image_id, encoded)) = generated_image_payload(&value) else {
                    continue;
                };
                if !handled.insert((session.id.clone(), image_id.to_string())) {
                    continue;
                }
                if !safe_generated_image_id(image_id) {
                    result.invalid += 1;
                    continue;
                }
                if let Some(extension) = encoded_generated_image_extension(encoded) {
                    let image_path = self
                        .codex_home
                        .join("generated_images")
                        .join(&session.id)
                        .join(format!("{image_id}.{extension}"));
                    if generated_image_extension_from_file(&image_path) == Some(extension) {
                        result.verified += 1;
                        continue;
                    }
                }
                let Some((bytes, extension)) = decode_generated_image(encoded) else {
                    result.invalid += 1;
                    continue;
                };
                let image_path = self
                    .codex_home
                    .join("generated_images")
                    .join(&session.id)
                    .join(format!("{image_id}.{extension}"));
                let already_valid =
                    generated_image_extension_from_file(&image_path) == Some(extension);
                if !already_valid {
                    if let Some(parent) = image_path.parent() {
                        fs::create_dir_all(parent).map_err(|error| {
                            format!("创建生成图片恢复目录失败 ({}): {}", parent.display(), error)
                        })?;
                    }
                    write_bytes_atomic(&image_path, &bytes).map_err(|error| {
                        format!("恢复生成图片失败 ({}): {}", image_path.display(), error)
                    })?;
                    result.recreated += 1;
                }
                if generated_image_extension_from_file(&image_path) == Some(extension) {
                    result.verified += 1;
                } else {
                    result.invalid += 1;
                }
            }
        }
        Ok(result)
    }

    fn repair_local_image_attachments(
        &self,
        sessions: &[SessionRepairRecord],
        protected: &ProtectedRolloutPrefixes,
    ) -> Result<LocalImageRepairResult, String> {
        let mut result = LocalImageRepairResult::default();
        let backup_dir = visibility_backup_dir();
        let mut backup_created = false;
        for session in sessions {
            if !safe_generated_image_id(&session.id) {
                result.images.invalid += 1;
                continue;
            }
            if !session.path.is_file() {
                continue;
            }
            let (rewritten, image_result, protected_change) =
                streaming_repair::prepare_local_images(
                    &session.path,
                    &self.codex_home,
                    &session.id,
                    protected_prefix_bytes(protected, &session.path, &session.id).unwrap_or(0),
                )?;
            result.images.add(image_result);
            if protected_change {
                result.skipped_protected_ancestors.push(session.id.clone());
                continue;
            }
            let Some(rewritten) = rewritten else {
                continue;
            };
            if !backup_created {
                fs::create_dir_all(&backup_dir)
                    .map_err(|error| format!("创建图片恢复备份目录失败: {error}"))?;
                backup_created = true;
            }
            let backup_path = backup_dir.join(
                session
                    .path
                    .file_name()
                    .and_then(|item| item.to_str())
                    .unwrap_or("session.jsonl"),
            );
            fs::copy(&session.path, &backup_path).map_err(|error| {
                format!("备份图片会话文件失败 ({}): {error}", session.path.display())
            })?;
            rewritten.commit(&session.path).map_err(|error| {
                format!(
                    "写入图片恢复会话文件失败 ({}): {error}",
                    session.path.display()
                )
            })?;
            preserve_file_mtime(&backup_path, &session.path);
            result.changed_rollout_files += 1;
            result.changed_session_ids.insert(session.id.clone());
        }
        if backup_created {
            result
                .backup_dirs
                .push(backup_dir.to_string_lossy().to_string());
        }
        Ok(result)
    }

    pub fn list_visibility_repair_providers(
        &self,
    ) -> Result<CodexSessionVisibilityRepairProviderList, String> {
        let default_provider = self.read_target_provider()?;
        let mut providers: Vec<(String, Vec<CodexSessionVisibilityRepairProviderSource>)> = vec![(
            default_provider.clone(),
            vec![CodexSessionVisibilityRepairProviderSource::Config],
        )];
        for db_path in self.sqlite_candidate_paths() {
            for provider in sqlite_provider_ids(&db_path)? {
                if let Some((_, sources)) = providers.iter_mut().find(|(id, _)| id == &provider) {
                    if !sources.contains(&CodexSessionVisibilityRepairProviderSource::Sqlite) {
                        sources.push(CodexSessionVisibilityRepairProviderSource::Sqlite);
                    }
                } else {
                    providers.push((
                        provider,
                        vec![CodexSessionVisibilityRepairProviderSource::Sqlite],
                    ));
                }
            }
        }
        providers.sort_by(|left, right| {
            (right.0 == default_provider)
                .cmp(&(left.0 == default_provider))
                .then_with(|| left.0.cmp(&right.0))
        });
        Ok(CodexSessionVisibilityRepairProviderList {
            default_provider: default_provider.clone(),
            providers: providers
                .into_iter()
                .map(|(id, sources)| CodexSessionVisibilityRepairProviderOption {
                    is_default: id == default_provider,
                    id,
                    sources,
                })
                .collect(),
        })
    }

    fn sessions_dir(&self) -> PathBuf {
        self.codex_home.join("sessions")
    }

    fn read_session_titles(&self) -> std::collections::HashMap<String, String> {
        let path = self.codex_home.join("session_index.jsonl");
        let Ok(content) = fs::read_to_string(path) else {
            return std::collections::HashMap::new();
        };
        content
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|value| {
                let id = read_string(&value, "id")?;
                let title = ["thread_name", "title", "name"]
                    .iter()
                    .find_map(|key| read_string(&value, key))
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())?;
                Some((id, title))
            })
            .collect()
    }

    fn write_session_title(&self, session_id: &str, title: &str) -> Result<(), String> {
        let path = self.codex_home.join("session_index.jsonl");
        let content = fs::read_to_string(&path).unwrap_or_default();
        let now = chrono::Utc::now();
        let now_seconds = now.timestamp();
        let now_millis = now.timestamp_millis();
        let now_rfc3339 = now.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let mut found = false;
        let mut lines = Vec::new();
        for line in content.lines() {
            let Ok(mut value) = serde_json::from_str::<Value>(line) else {
                lines.push(line.to_string());
                continue;
            };
            if read_string(&value, "id").as_deref() != Some(session_id) {
                lines.push(line.to_string());
                continue;
            }
            found = true;
            let Some(object) = value.as_object_mut() else {
                lines.push(line.to_string());
                continue;
            };
            object.insert("thread_name".to_string(), Value::String(title.to_string()));
            if object.contains_key("title") {
                object.insert("title".to_string(), Value::String(title.to_string()));
            }
            let updated_at = match object.get("updated_at") {
                Some(Value::Number(_)) => Value::from(now_seconds),
                _ => Value::String(now_rfc3339.clone()),
            };
            object.insert("updated_at".to_string(), updated_at);
            if object.contains_key("updated_at_ms") {
                object.insert("updated_at_ms".to_string(), Value::from(now_millis));
            }
            lines.push(
                serde_json::to_string(&value)
                    .map_err(|error| format!("序列化会话名称失败: {}", error))?,
            );
        }
        if !found {
            lines.push(
                serde_json::to_string(&serde_json::json!({
                    "id": session_id,
                    "thread_name": title,
                    "updated_at": now_rfc3339
                }))
                .map_err(|error| format!("序列化会话名称失败: {}", error))?,
            );
        }
        let mut next = lines.join("\n");
        next.push('\n');
        write_bytes_atomic(&path, next.as_bytes())
            .map_err(|error| format!("保存会话名称失败: {}", error))
    }

    fn update_sqlite_session_title(&self, session_id: &str, title: &str) -> Result<(), String> {
        for db_path in self.sqlite_candidate_paths() {
            let connection = Connection::open(&db_path).map_err(|error| {
                format!("打开会话 SQLite 失败 ({}): {}", db_path.display(), error)
            })?;
            let columns = sqlite_thread_columns_with_connection(&connection)?;
            let mut assignments = Vec::new();
            if columns.contains("title") {
                assignments.push("title = ?1");
            }
            if columns.contains("name") {
                assignments.push("name = ?1");
            }
            if assignments.is_empty() {
                continue;
            }
            connection
                .execute(
                    &format!(
                        "UPDATE threads SET {} WHERE id = ?2",
                        assignments.join(", ")
                    ),
                    params![title, session_id],
                )
                .map_err(|error| format!("同步会话名称失败 ({}): {}", db_path.display(), error))?;
        }
        Ok(())
    }

    fn update_sqlite_session_cwd(&self, session_id: &str, cwd: &str) -> Result<(), String> {
        for db_path in self.sqlite_candidate_paths() {
            let connection = Connection::open(&db_path).map_err(|error| {
                format!("打开会话 SQLite 失败 ({}): {}", db_path.display(), error)
            })?;
            let columns = sqlite_thread_columns_with_connection(&connection)?;
            if !columns.contains("cwd") {
                continue;
            }
            connection
                .execute(
                    "UPDATE threads SET cwd = ?1 WHERE id = ?2",
                    params![cwd, session_id],
                )
                .map_err(|error| {
                    format!("同步会话工作目录失败 ({}): {}", db_path.display(), error)
                })?;
        }
        Ok(())
    }

    pub(crate) fn hide_sessions_from_codex_indexes(
        &self,
        session_ids: &[String],
    ) -> Result<(), String> {
        self.set_sqlite_session_visibility(session_ids, false)?;
        self.remove_session_index_entries(session_ids)?;
        Ok(())
    }

    pub(crate) fn codex_indexes_contain_visible_sessions(
        &self,
        session_ids: &[String],
    ) -> Result<bool, String> {
        if session_ids.is_empty() {
            return Ok(false);
        }
        if session_ids.len() > 400 {
            for chunk in session_ids.chunks(400) {
                if self.codex_indexes_contain_visible_sessions(chunk)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        let ids = session_ids
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let index_path = self.codex_home.join("session_index.jsonl");
        if index_path.exists() {
            let content = fs::read_to_string(&index_path)
                .map_err(|error| format!("读取 session_index.jsonl 失败: {}", error))?;
            if content.lines().any(|line| {
                serde_json::from_str::<Value>(line)
                    .ok()
                    .and_then(|value| read_string(&value, "id"))
                    .is_some_and(|id| ids.contains(id.as_str()))
            }) {
                return Ok(true);
            }
        }

        let placeholders = std::iter::repeat_n("?", session_ids.len())
            .collect::<Vec<_>>()
            .join(", ");
        for db_path in self.sqlite_candidate_paths() {
            let connection = Connection::open(&db_path).map_err(|error| {
                format!("打开 Codex 会话索引失败 ({}): {}", db_path.display(), error)
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置 Codex 会话索引等待时间失败: {}", error))?;
            let thread_columns = sqlite_thread_columns_with_connection(&connection)?;
            if thread_columns.contains("id") {
                let visible_predicate = if thread_columns.contains("archived") {
                    " AND COALESCE(archived, 0) <> 1"
                } else {
                    ""
                };
                let count = connection
                    .query_row(
                        &format!(
                            "SELECT COUNT(*) FROM threads WHERE id IN ({}){}",
                            placeholders, visible_predicate
                        ),
                        rusqlite::params_from_iter(session_ids.iter()),
                        |row| row.get::<_, usize>(0),
                    )
                    .map_err(|error| {
                        format!(
                            "检查 Codex 线程可见性失败 ({}): {}",
                            db_path.display(),
                            error
                        )
                    })?;
                if count > 0 {
                    return Ok(true);
                }
            }
            let catalog_columns =
                sqlite_table_columns_with_connection(&connection, "local_thread_catalog")?;
            if catalog_columns.contains("thread_id") {
                let local_only = if catalog_columns.contains("host_id") {
                    " AND host_id = 'local'"
                } else {
                    ""
                };
                let visible_only = if catalog_columns.contains("missing_candidate") {
                    " AND COALESCE(missing_candidate, 0) <> 1"
                } else {
                    ""
                };
                let count = connection
                    .query_row(
                        &format!(
                            "SELECT COUNT(*) FROM local_thread_catalog WHERE thread_id IN ({}){}{}",
                            placeholders, local_only, visible_only
                        ),
                        rusqlite::params_from_iter(session_ids.iter()),
                        |row| row.get::<_, usize>(0),
                    )
                    .map_err(|error| {
                        format!(
                            "检查 Codex 侧栏可见性失败 ({}): {}",
                            db_path.display(),
                            error
                        )
                    })?;
                if count > 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn restore_sessions_to_codex_indexes(&self, session_ids: &[String]) -> Result<(), String> {
        self.set_sqlite_session_visibility(session_ids, true)?;
        let selected_ids = session_ids.iter().cloned().collect::<HashSet<_>>();
        let sessions = self
            .list_sessions(None, None)?
            .into_iter()
            .filter(|session| selected_ids.contains(&session.id))
            .collect::<Vec<_>>();
        if sessions.len() != selected_ids.len() {
            let found = sessions
                .iter()
                .map(|session| session.id.as_str())
                .collect::<HashSet<_>>();
            let missing = selected_ids
                .iter()
                .filter(|id| !found.contains(id.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            return Err(format!("恢复后的会话文件不可读: {}", missing.join(", ")));
        }
        let repair_records = sessions
            .iter()
            .map(|session| SessionRepairRecord {
                id: session.id.clone(),
                title: session.title.clone(),
                path: PathBuf::from(&session.path),
                updated_at: session.updated_at,
            })
            .collect::<Vec<_>>();
        let target_provider = self.read_target_provider()?;
        self.repair_sqlite_visibility(&target_provider, Some(&repair_records), None)?;
        self.repair_session_index(&repair_records)?;
        let catalog = self.repair_desktop_catalog(&target_provider, &repair_records)?;
        if !catalog.missing_ids.is_empty() {
            return Err(format!(
                "恢复 Codex 侧栏目录失败: {}",
                catalog.missing_ids.join(", ")
            ));
        }
        self.repair_desktop_projects(&repair_records)?;
        Ok(())
    }

    fn set_sqlite_session_visibility(
        &self,
        session_ids: &[String],
        visible: bool,
    ) -> Result<usize, String> {
        if session_ids.is_empty() {
            return Ok(0);
        }
        if session_ids.len() > 400 {
            let mut updated = 0usize;
            for chunk in session_ids.chunks(400) {
                updated += self.set_sqlite_session_visibility(chunk, visible)?;
            }
            return Ok(updated);
        }
        let placeholders = std::iter::repeat_n("?", session_ids.len())
            .collect::<Vec<_>>()
            .join(", ");
        let mut updated = 0usize;
        for db_path in self.sqlite_candidate_paths() {
            let connection = Connection::open(&db_path).map_err(|error| {
                format!("打开 Codex 会话索引失败 ({}): {}", db_path.display(), error)
            })?;
            let thread_columns = sqlite_thread_columns_with_connection(&connection)?;
            let catalog_columns =
                sqlite_table_columns_with_connection(&connection, "local_thread_catalog")?;
            let has_threads = thread_columns.contains("id");
            let has_catalog = catalog_columns.contains("thread_id");
            if !has_threads && !has_catalog {
                continue;
            }
            drop(connection);
            backup_sqlite_file(&db_path)?;

            let mut connection = Connection::open(&db_path).map_err(|error| {
                format!(
                    "重新打开 Codex 会话索引失败 ({}): {}",
                    db_path.display(),
                    error
                )
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置 Codex 会话索引等待时间失败: {}", error))?;
            let transaction = connection
                .transaction()
                .map_err(|error| format!("开启 Codex 会话索引事务失败: {}", error))?;

            if has_threads {
                let sql = if visible {
                    let mut assignments = Vec::new();
                    let mut predicates = Vec::new();
                    if thread_columns.contains("archived") {
                        assignments.push("archived = 0");
                        predicates.push("COALESCE(archived, 0) <> 0");
                    }
                    if thread_columns.contains("archived_at") {
                        assignments.push("archived_at = NULL");
                        predicates.push("archived_at IS NOT NULL");
                    }
                    (!assignments.is_empty()).then(|| {
                        format!(
                            "UPDATE threads SET {} WHERE id IN ({}) AND ({})",
                            assignments.join(", "),
                            placeholders,
                            predicates.join(" OR ")
                        )
                    })
                } else if thread_columns.contains("archived") {
                    let mut assignments = vec!["archived = 1".to_string()];
                    if thread_columns.contains("archived_at") {
                        assignments.push(format!("archived_at = {}", now_timestamp()));
                    }
                    Some(format!(
                        "UPDATE threads SET {} WHERE id IN ({}) AND COALESCE(archived, 0) <> 1",
                        assignments.join(", "),
                        placeholders
                    ))
                } else {
                    Some(format!(
                        "DELETE FROM threads WHERE id IN ({})",
                        placeholders
                    ))
                };
                if let Some(sql) = sql {
                    updated += transaction
                        .execute(&sql, rusqlite::params_from_iter(session_ids.iter()))
                        .map_err(|error| {
                            format!(
                                "更新 Codex 线程可见性失败 ({}): {}",
                                db_path.display(),
                                error
                            )
                        })?;
                }
            }

            let mut catalog_updated = 0usize;
            if has_catalog {
                let local_only = if catalog_columns.contains("host_id") {
                    " AND host_id = 'local'"
                } else {
                    ""
                };
                let sql = if catalog_columns.contains("missing_candidate") {
                    format!(
                        "UPDATE local_thread_catalog SET missing_candidate = {} WHERE thread_id IN ({}){} AND COALESCE(missing_candidate, 0) <> {}",
                        usize::from(!visible),
                        placeholders,
                        local_only,
                        usize::from(!visible)
                    )
                } else if visible {
                    String::new()
                } else {
                    format!(
                        "DELETE FROM local_thread_catalog WHERE thread_id IN ({}){}",
                        placeholders, local_only
                    )
                };
                if !sql.is_empty() {
                    catalog_updated = transaction
                        .execute(&sql, rusqlite::params_from_iter(session_ids.iter()))
                        .map_err(|error| {
                            format!(
                                "更新 Codex 侧栏可见性失败 ({}): {}",
                                db_path.display(),
                                error
                            )
                        })?;
                    updated += catalog_updated;
                }
            }
            if catalog_updated > 0
                && sqlite_table_exists_with_connection(
                    &transaction,
                    "local_thread_catalog_metadata",
                )?
            {
                transaction
                    .execute(
                        "INSERT INTO local_thread_catalog_metadata (id, catalog_revision) VALUES (1, 1) \
                         ON CONFLICT(id) DO UPDATE SET catalog_revision = catalog_revision + 1",
                        [],
                    )
                    .map_err(|error| format!("更新 Codex 侧栏目录版本失败: {}", error))?;
            }
            transaction
                .commit()
                .map_err(|error| format!("提交 Codex 会话索引更新失败: {}", error))?;
        }
        Ok(updated)
    }

    fn remove_session_index_entries(&self, session_ids: &[String]) -> Result<usize, String> {
        if session_ids.is_empty() {
            return Ok(0);
        }
        let path = self.codex_home.join("session_index.jsonl");
        if !path.exists() {
            return Ok(0);
        }
        let content = fs::read_to_string(&path)
            .map_err(|error| format!("读取 session_index.jsonl 失败: {}", error))?;
        let ids = session_ids
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let mut removed = 0usize;
        let mut lines = Vec::new();
        for line in content.lines() {
            let remove = serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|value| read_string(&value, "id"))
                .is_some_and(|id| ids.contains(id.as_str()));
            if remove {
                removed += 1;
            } else {
                lines.push(line);
            }
        }
        if removed == 0 {
            return Ok(0);
        }
        let backup_dir = visibility_backup_dir();
        fs::create_dir_all(&backup_dir)
            .map_err(|error| format!("创建会话索引备份目录失败: {}", error))?;
        fs::copy(&path, backup_dir.join("session_index.jsonl"))
            .map_err(|error| format!("备份 session_index.jsonl 失败: {}", error))?;
        let mut next = lines.join("\n");
        if !next.is_empty() {
            next.push('\n');
        }
        write_bytes_atomic(&path, next.as_bytes())
            .map_err(|error| format!("更新 session_index.jsonl 失败: {}", error))?;
        Ok(removed)
    }

    /// 删除轮次/消息只能作用于当前写入段：更早的分段被后继段的 history_base 按字节引用，
    /// 一旦改写整条会话历史就会失效。
    fn find_mutable_session_turn(
        &self,
        session_id: &str,
        head_path: &Path,
        turn_id: &str,
    ) -> Result<(ParsedSessionTurn, bool), String> {
        match find_session_turn(head_path, turn_id) {
            Ok(found) => Ok(found),
            Err(error) => {
                let split = self
                    .find_session_lineage(session_id)
                    .map(|lineage| lineage.is_split())
                    .unwrap_or(false);
                if split {
                    Err(
                        "该轮次位于 Codex 已固定的历史分段中，只能删除当前分段里的对话内容"
                            .to_string(),
                    )
                } else {
                    Err(error)
                }
            }
        }
    }

    fn find_session_path(&self, session_id: &str) -> Result<PathBuf, String> {
        self.canonical_session_records()?
            .into_iter()
            .find(|session| session.id == session_id)
            .map(|session| PathBuf::from(session.path))
            .ok_or_else(|| format!("会话不存在: {}", session_id))
    }

    fn validated_turn_backup_path(
        &self,
        session_path: &Path,
        backup_id: &str,
    ) -> Result<PathBuf, String> {
        let backup_id = backup_id.trim();
        if backup_id.is_empty()
            || Path::new(backup_id)
                .file_name()
                .and_then(|value| value.to_str())
                != Some(backup_id)
        {
            return Err("无效的会话删除备份".to_string());
        }
        let session_hash = short_hash(&session_path.to_string_lossy());
        let valid_suffix = ["turn-delete", "message-delete"]
            .iter()
            .any(|operation| backup_id.ends_with(&format!("-{operation}-{session_hash}.jsonl")));
        if !valid_suffix {
            return Err("会话删除备份与目标会话不匹配".to_string());
        }
        let path = session_edit_backup_dir().join(backup_id);
        if !path.is_file() {
            return Err("会话删除备份不存在".to_string());
        }
        Ok(path)
    }

    fn backup_session_file(&self, path: &Path, operation: &str) -> Result<PathBuf, String> {
        let backup_dir = session_edit_backup_dir();
        fs::create_dir_all(&backup_dir)
            .map_err(|error| format!("创建会话备份目录失败: {}", error))?;
        let file_name = format!(
            "{}-{}-{}.jsonl",
            chrono::Utc::now().format("%Y%m%d-%H%M%S-%6f"),
            operation,
            short_hash(&path.to_string_lossy())
        );
        let backup_path = backup_dir.join(file_name);
        if fs::hard_link(path, &backup_path).is_err() {
            fs::copy(path, &backup_path).map_err(|error| format!("备份目标会话失败: {}", error))?;
        }
        Ok(backup_path)
    }

    fn trash_dir(&self) -> PathBuf {
        session_trash_dir(&self.codex_home)
    }

    fn legacy_trash_dir(&self) -> PathBuf {
        self.codex_home
            .join(".codex-switcher")
            .join("session-trash")
    }

    fn trash_dirs(&self) -> Vec<PathBuf> {
        let primary = self.trash_dir();
        let legacy = self.legacy_trash_dir();
        if legacy == primary {
            vec![primary]
        } else {
            vec![primary, legacy]
        }
    }

    fn migrate_legacy_trash(&self) {
        migrate_directory_files(&self.legacy_trash_dir(), &self.trash_dir());
    }

    pub(crate) fn read_target_provider(&self) -> Result<String, String> {
        let config_path = self.codex_home.join("config.toml");
        if !config_path.exists() {
            return Ok("openai".to_string());
        }
        let content = fs::read_to_string(&config_path)
            .map_err(|error| format!("读取 Codex config.toml 失败: {}", error))?;
        let document = content
            .parse::<toml_edit::Document>()
            .map_err(|e| format!("解析 Codex config.toml 失败：{e}"))?;
        Ok(document
            .get("model_provider")
            .and_then(toml_edit::Item::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("openai")
            .to_string())
    }

    /// Use the destination's configured/catalog model, never an API-only model
    /// restored from an old thread. No hard-coded model names or network calls.
    fn read_repair_model(&self, provider: &str) -> Result<Option<String>, String> {
        let config = self.codex_home.join("config.toml");
        if !config.exists() {
            return Ok(None);
        }
        let document = fs::read_to_string(config)
            .map_err(|e| e.to_string())?
            .parse::<toml_edit::Document>()
            .map_err(|e| e.to_string())?;
        let configured = document
            .get("model")
            .and_then(toml_edit::Item::as_str)
            .filter(|s| !s.trim().is_empty());
        let catalog_path = document
            .get("model_catalog_json")
            .and_then(toml_edit::Item::as_str)
            .map(|path| self.codex_home.join(path))
            .or_else(|| (provider == "openai").then(|| self.codex_home.join("models_cache.json")));
        let catalog = catalog_path
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let models = catalog
            .as_ref()
            .and_then(|value| value.get("models"))
            .and_then(Value::as_array);
        let selected = models.and_then(|models| {
            configured
                .and_then(|name| {
                    models
                        .iter()
                        .find(|model| model["slug"].as_str() == Some(name))
                })
                .or_else(|| {
                    models
                        .iter()
                        .filter(|model| model["visibility"].as_str() != Some("hide"))
                        .min_by_key(|model| model["priority"].as_i64().unwrap_or(i64::MAX))
                })
                .and_then(|model| model["slug"].as_str())
        });
        Ok(selected.or(configured).map(str::to_string))
    }

    fn repair_sqlite_visibility(
        &self,
        target_provider: &str,
        sessions: Option<&[SessionRepairRecord]>,
        forced_model: Option<&str>,
    ) -> Result<(usize, Vec<String>), String> {
        self.repair_sqlite_visibility_with_metadata(target_provider, sessions, forced_model, None)
    }

    fn repair_sqlite_visibility_with_metadata(
        &self,
        target_provider: &str,
        sessions: Option<&[SessionRepairRecord]>,
        forced_model: Option<&str>,
        metadata_cache: Option<&HashMap<String, SessionSqliteMetadata>>,
    ) -> Result<(usize, Vec<String>), String> {
        let mut repaired = 0usize;
        let mut backup_dirs = Vec::new();
        for db_path in self.sqlite_candidate_paths() {
            let (changed, backup_dir) = repair_sqlite_db_with_options(
                &db_path,
                target_provider,
                sessions,
                forced_model,
                metadata_cache,
                true,
            )?;
            if changed > 0 {
                if let Some(backup_dir) = backup_dir {
                    backup_dirs.push(backup_dir);
                }
                repaired += changed;
            }
        }
        Ok((repaired, backup_dirs))
    }

    /// Call while the desktop instance is stopped, after resetting stale projections.
    /// Loading the thread through the native runtime builds its paginated display index;
    /// simply restarting the desktop does not populate an absent projection.
    pub(crate) fn hydrate_missing_history_projections(
        &self,
        session_ids: Option<&[String]>,
    ) -> Result<usize, String> {
        self.hydrate_missing_history_projections_with(session_ids, run_codex_history_hydration)
    }

    pub(crate) fn hydrate_missing_history_projections_with(
        &self,
        session_ids: Option<&[String]>,
        hydrate: impl FnOnce(&Path, &[String]) -> Result<(), String>,
    ) -> Result<usize, String> {
        let selected = normalized_id_set(session_ids.map(|ids| ids.to_vec()));
        let protected = self.protected_rollout_prefixes();
        // Hydration needs identity and lineage, not a display title. A writable
        // segment may have no user message and otherwise require a full scan.
        let sessions = self.session_lineage_entries_from_paths_with_titles(
            collect_jsonl_files(&self.sessions_dir())?,
            false,
        )?;
        let mut missing = HashSet::new();
        let mut expected = HashSet::new();
        for path in self.thread_history_db_paths() {
            let db = Connection::open(path).map_err(|e| e.to_string())?;
            if !sqlite_table_exists_with_connection(&db, "thread_history_projection_state")? {
                continue;
            }
            for entry in &sessions {
                let session = &entry.record;
                if selected
                    .as_ref()
                    .is_some_and(|ids| !ids.contains(&session.id))
                {
                    continue;
                }
                // Only the current writable segment can be hydrated. Check its
                // state before scanning rollout contents, so healthy large files
                // do not incur another full read during every account switch.
                let head = entry.lineage.head();
                if head.retained.is_some() || protected.contains_key(&head.physical_id) {
                    continue;
                }
                let exists: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM thread_history_projection_state WHERE thread_id=?1)",
                    params![head.physical_id], |row| row.get(0),
                ).map_err(|e| e.to_string())?;
                if exists {
                    continue;
                }
                for target in lineage_projection_targets(&entry.lineage)? {
                    if target.retained || target.physical_id != head.physical_id {
                        continue;
                    }
                    missing.insert(session.id.clone());
                    expected.insert(target.physical_id);
                }
            }
        }
        if missing.is_empty() {
            return Ok(0);
        }
        let mut ids = missing.into_iter().collect::<Vec<_>>();
        ids.sort();
        hydrate(&self.codex_home, &ids)?;
        for path in self.thread_history_db_paths() {
            let db = Connection::open(path).map_err(|e| e.to_string())?;
            for id in expected.clone() {
                let exists: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM thread_history_projection_state WHERE thread_id=?1)",
                    params![id], |row| row.get(0),
                ).map_err(|e| e.to_string())?;
                if exists {
                    expected.remove(&id);
                }
            }
        }
        if !expected.is_empty() {
            return Err(format!(
                "Codex 未能重建 {} 条分页历史，请重试恢复",
                expected.len()
            ));
        }
        Ok(ids.len())
    }

    fn preflight_visibility_databases(&self) -> Result<(), String> {
        for path in self.sqlite_candidate_paths() {
            let connection = Connection::open(&path)
                .map_err(|error| format!("修复 SQLite 失败 ({}): {}", path.display(), error))?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("修复 SQLite 失败 ({}): {}", path.display(), error))?;
            connection
                .query_row("SELECT COUNT(*) FROM sqlite_master", [], |_| Ok(()))
                .map_err(|error| format!("修复 SQLite 失败 ({}): {}", path.display(), error))?;
        }
        Ok(())
    }
    fn reset_stale_thread_history_projections(
        &self,
        sessions: &[SessionRepairRecord],
        force_session_ids: &HashSet<String>,
    ) -> Result<(usize, Vec<String>, Vec<String>), String> {
        if sessions.is_empty() {
            return Ok((0, Vec::new(), Vec::new()));
        }
        // 投影按物理段记录。被后继段引用的段在切段前就已经投影完整，Codex 读取时按
        // 继承边界过滤，这里不去触碰它们（删掉后 Codex 未必会为非当前段重建）；只校对
        // 当前写入段（链尾）。
        let lineages = self
            .session_lineage_entries()?
            .into_iter()
            .map(|entry| (entry.record.id.clone(), entry.lineage))
            .collect::<HashMap<_, _>>();
        let mut targets: Vec<(String, SegmentProjectionTarget)> = Vec::new();
        let mut warnings = Vec::new();
        let protected = self.protected_rollout_prefixes();
        for session in sessions {
            match lineages.get(&session.id) {
                Some(lineage) => {
                    let lineage_targets = match lineage_projection_targets(lineage) {
                        Ok(targets) => targets,
                        Err(error) => {
                            warnings.push(format!(
                                "分页历史投影跳过会话 {} ({}): {}",
                                session.id,
                                session.path.display(),
                                error
                            ));
                            continue;
                        }
                    };
                    for target in lineage_targets {
                        if !target.retained {
                            targets.push((session.id.clone(), target));
                        }
                    }
                }
                None => {
                    let target = match paginated_rollout_projection_target(&session.path) {
                        Ok(target) => target,
                        Err(error) => {
                            warnings.push(format!(
                                "分页历史投影跳过会话 {} ({}): {}",
                                session.id,
                                session.path.display(),
                                error
                            ));
                            continue;
                        }
                    };
                    if let Some(target) = target {
                        targets.push((
                            session.id.clone(),
                            SegmentProjectionTarget {
                                physical_id: session.id.clone(),
                                retained: false,
                                next_byte_offset: target.next_byte_offset,
                                next_ordinal: target.next_ordinal,
                                turn_count: target.turn_count,
                            },
                        ));
                    }
                }
            }
        }
        if targets.is_empty() {
            return Ok((0, Vec::new(), warnings));
        }

        let mut reset_session_ids = HashSet::new();
        let mut backup_dirs = Vec::new();
        for db_path in self.thread_history_db_paths() {
            let connection = Connection::open(&db_path).map_err(|error| {
                format!(
                    "打开 Codex 分页历史数据库失败 ({}): {error}",
                    db_path.display()
                )
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置分页历史数据库等待时间失败: {error}"))?;
            if !sqlite_table_exists_with_connection(&connection, "thread_history_projection_state")?
            {
                continue;
            }
            let has_turns = sqlite_table_exists_with_connection(&connection, "thread_turns")?;
            let has_items = sqlite_table_exists_with_connection(&connection, "thread_items")?;
            let mut stale_ids = Vec::new();
            for (session_id, target) in &targets {
                let physical_id = &target.physical_id;
                let state = connection
                    .query_row(
                        "SELECT next_rollout_byte_offset, next_rollout_ordinal FROM thread_history_projection_state WHERE thread_id = ?1",
                        params![physical_id],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                    )
                    .optional()
                    .map_err(|error| format!("读取分页历史投影状态失败: {error}"))?;
                let turn_count = if has_turns {
                    connection
                        .query_row(
                            "SELECT COUNT(*) FROM thread_turns WHERE thread_id = ?1",
                            params![physical_id],
                            |row| row.get::<_, usize>(0),
                        )
                        .map_err(|error| format!("统计分页历史对话轮次失败: {error}"))?
                } else {
                    0
                };
                let item_count = if has_items {
                    connection
                        .query_row(
                            "SELECT COUNT(*) FROM thread_items WHERE thread_id = ?1",
                            params![physical_id],
                            |row| row.get::<_, usize>(0),
                        )
                        .map_err(|error| format!("统计分页历史项目失败: {error}"))?
                } else {
                    0
                };
                let state_is_stale = state.is_some_and(|(next_byte_offset, next_ordinal)| {
                    next_byte_offset != target.next_byte_offset
                        || next_ordinal != target.next_ordinal
                });
                let rows_without_state = state.is_none() && (turn_count > 0 || item_count > 0);
                let turn_projection_is_stale =
                    target.turn_count > 0 && turn_count != target.turn_count;
                if force_session_ids.contains(session_id)
                    || state_is_stale
                    || rows_without_state
                    || turn_projection_is_stale
                {
                    // fork 祖先可能仍在会话列表中；删除其投影会连同子会话继承的图片一起隐藏。
                    if protected.contains_key(physical_id) {
                        warnings.push(format!(
                            "会话 {physical_id} 的分页投影仍被其他会话引用，已保留祖先投影"
                        ));
                        continue;
                    }
                    stale_ids.push(physical_id.clone());
                }
            }
            drop(connection);
            if stale_ids.is_empty() {
                continue;
            }

            backup_dirs.push(backup_sqlite_file(&db_path)?);
            let mut connection = Connection::open(&db_path).map_err(|error| {
                format!(
                    "重新打开 Codex 分页历史数据库失败 ({}): {error}",
                    db_path.display()
                )
            })?;
            connection
                .busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| format!("设置分页历史数据库写入等待时间失败: {error}"))?;
            let transaction = connection
                .transaction()
                .map_err(|error| format!("开启分页历史投影重建事务失败: {error}"))?;
            for session_id in stale_ids {
                for table in [
                    "thread_items",
                    "thread_turns",
                    "thread_history_projection_state",
                ] {
                    if !sqlite_table_exists_with_connection(&transaction, table)? {
                        continue;
                    }
                    transaction
                        .execute(
                            &format!("DELETE FROM {table} WHERE thread_id = ?1"),
                            params![session_id],
                        )
                        .map_err(|error| {
                            format!(
                                "清理分页历史投影失败 ({} / {table}): {error}",
                                db_path.display()
                            )
                        })?;
                }
                reset_session_ids.insert(session_id);
            }
            transaction
                .commit()
                .map_err(|error| format!("提交分页历史投影重建失败: {error}"))?;
        }
        backup_dirs.sort();
        backup_dirs.dedup();
        Ok((reset_session_ids.len(), backup_dirs, warnings))
    }

    /// 扫描 sessions/archived_sessions 下所有 rollout 首行，收集被 fork 子会话引用的祖先前缀。
    fn protected_rollout_prefixes(&self) -> ProtectedRolloutPrefixes {
        let mut protected = ProtectedRolloutPrefixes::new();
        let mut directories = vec![
            self.sessions_dir(),
            self.codex_home.join("archived_sessions"),
        ];
        while let Some(directory) = directories.pop() {
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    directories.push(path);
                    continue;
                }
                if !kind.is_file()
                    || path.extension().and_then(|value| value.to_str()) != Some("jsonl")
                {
                    continue;
                }
                let Some(base) = read_rollout_history_base(&path) else {
                    continue;
                };
                let slot = protected.entry(base.thread_id).or_insert(0);
                *slot = (*slot).max(base.end_byte_offset);
            }
        }
        protected
    }

    #[cfg(test)]
    fn repair_rollout_visibility(
        &self,
        target_provider: &str,
        sessions: &[SessionRepairRecord],
        rewrite_all_meta: bool,
    ) -> Result<(usize, Vec<String>), String> {
        let outcome = self.repair_rollout_visibility_guarded(
            target_provider,
            sessions,
            rewrite_all_meta,
            &self.protected_rollout_prefixes(),
        )?;
        Ok((outcome.changed, outcome.backup_dirs))
    }

    #[cfg(test)]
    fn repair_rollout_visibility_guarded(
        &self,
        target_provider: &str,
        sessions: &[SessionRepairRecord],
        rewrite_all_meta: bool,
        protected: &ProtectedRolloutPrefixes,
    ) -> Result<RolloutRewriteOutcome, String> {
        self.repair_rollout_visibility_with_context(
            target_provider,
            sessions,
            rewrite_all_meta,
            protected,
            false,
        )
    }

    fn repair_rollout_visibility_with_context(
        &self,
        target_provider: &str,
        sessions: &[SessionRepairRecord],
        rewrite_all_meta: bool,
        protected: &ProtectedRolloutPrefixes,
        recover_context: bool,
    ) -> Result<RolloutRewriteOutcome, String> {
        let mut outcome = RolloutRewriteOutcome::default();
        if sessions.is_empty() {
            return Ok(outcome);
        }
        let backup_dir = visibility_backup_dir();
        let mut changed = 0usize;
        let mut backup_created = false;
        let recovery_model = if recover_context {
            self.read_repair_model(target_provider)?
        } else {
            None
        };
        for session in sessions {
            if !recover_context {
                let staged = streaming_repair::prepare_visibility(
                    &session.path,
                    Some((target_provider, rewrite_all_meta)),
                    protected_prefix_bytes(protected, &session.path, &session.id).unwrap_or(0),
                    true,
                    false,
                );
                let staged = match staged {
                    Ok((_, true)) => {
                        outcome.skipped_protected_ancestors.push(session.id.clone());
                        continue;
                    }
                    Ok((Some(staged), false)) => staged,
                    Ok((None, false)) => continue,
                    Err(error) => {
                        outcome
                            .warnings
                            .push(format!("完整历史修复跳过会话 {}：{error}", session.id));
                        continue;
                    }
                };
                let result = (|| -> Result<(), String> {
                    fs::create_dir_all(&backup_dir).map_err(|e| e.to_string())?;
                    backup_created = true;
                    let backup = backup_dir.join(session.path.file_name().unwrap_or_default());
                    fs::copy(&session.path, &backup).map_err(|e| format!("备份会话失败：{e}"))?;
                    staged.commit(&session.path)?;
                    preserve_file_mtime(&backup, &session.path);
                    Ok(())
                })();
                match result {
                    Ok(()) => {
                        changed += 1;
                        outcome.changed_session_ids.insert(session.id.clone());
                    }
                    Err(error) => outcome
                        .warnings
                        .push(format!("完整历史修复跳过会话 {}：{error}", session.id)),
                }
                continue;
            }
            let content = match fs::read_to_string(&session.path) {
                Ok(content) => content,
                Err(error) => {
                    outcome.warnings.push(format!(
                        "完整历史修复跳过会话 {} ({}): 读取失败：{}",
                        session.id,
                        session.path.display(),
                        error
                    ));
                    continue;
                }
            };
            // Explicit context recovery also restores destination resume settings;
            // ordinary visibility repair continues to preserve model settings.
            let resume_rewrite = if recover_context {
                rewrite_recovery_resume_settings(
                    &content,
                    target_provider,
                    recovery_model.as_deref(),
                    protected_prefix_bytes(protected, &session.path, &session.id).unwrap_or(0),
                )?
            } else {
                None
            };
            let base_content = resume_rewrite.as_deref().unwrap_or(&content);
            let item_id_rewrite = match rewrite_rollout_item_ids(
                base_content,
                protected_prefix_bytes(protected, &session.path, &session.id).unwrap_or(0),
            ) {
                Ok(rewrite) => rewrite,
                Err(error) => {
                    outcome.warnings.push(format!(
                        "完整历史修复跳过会话 {} ({}): {}",
                        session.id,
                        session.path.display(),
                        error
                    ));
                    continue;
                }
            };
            let base_content = item_id_rewrite.as_deref().unwrap_or(base_content);
            let provider_rewrite = match rewrite_session_meta_provider(
                base_content,
                target_provider,
                rewrite_all_meta,
            ) {
                Ok(rewrite) => rewrite,
                Err(error) => {
                    outcome.warnings.push(format!(
                        "完整历史修复跳过会话 {} ({}): {}",
                        session.id,
                        session.path.display(),
                        error
                    ));
                    continue;
                }
            };
            let ordinal_rewrite = match normalize_paginated_rollout_ordinals(
                provider_rewrite.as_deref().unwrap_or(base_content),
            ) {
                Ok(rewrite) => rewrite,
                Err(error) => {
                    outcome.warnings.push(format!(
                        "完整历史修复跳过会话 {} ({}): {}",
                        session.id,
                        session.path.display(),
                        error
                    ));
                    continue;
                }
            };
            let visibility_rewrite = ordinal_rewrite
                .or(provider_rewrite)
                .or(item_id_rewrite)
                .or(resume_rewrite);
            let visibility_rewrite = visibility_rewrite.filter(|next| {
                !recover_context
                    || protected_prefix_bytes(protected, &session.path, &session.id)
                        .is_none_or(|bytes| rollout_prefix_preserved(&content, next, bytes))
            });
            // Ordinary history repair never reduces context. The explicitly selected
            // recovery mode appends a bounded user-input snapshot, retaining originals.
            let context_rewrite = if recover_context {
                recover_rollout_context(
                    &self.codex_home,
                    &session.path,
                    visibility_rewrite.as_deref().unwrap_or(&content),
                )?
            } else {
                None
            };
            let recovered = context_rewrite.is_some();
            let visibility_rewrite = context_rewrite.or(visibility_rewrite);
            let Some(next) = visibility_rewrite else {
                continue;
            };
            if let Some(protected_bytes) =
                protected_prefix_bytes(protected, &session.path, &session.id)
            {
                if !rollout_prefix_preserved(&content, &next, protected_bytes) {
                    // 这个会话是其他会话的 fork 来源，前缀一旦改动子会话历史就会失效，宁可跳过。
                    outcome.skipped_protected_ancestors.push(session.id.clone());
                    continue;
                }
            }
            if !backup_created {
                if let Err(error) = fs::create_dir_all(&backup_dir) {
                    outcome.warnings.push(format!(
                        "完整历史修复跳过会话 {} ({}): 创建备份目录失败：{}",
                        session.id,
                        session.path.display(),
                        error
                    ));
                    continue;
                }
                backup_created = true;
            }
            let backup_path = backup_dir.join(
                session
                    .path
                    .file_name()
                    .and_then(|item| item.to_str())
                    .unwrap_or("session.jsonl"),
            );
            if let Err(error) = fs::copy(&session.path, &backup_path) {
                outcome.warnings.push(format!(
                    "完整历史修复跳过会话 {} ({}): 备份失败：{}",
                    session.id,
                    session.path.display(),
                    error
                ));
                continue;
            }
            if let Err(error) = write_bytes_atomic(&session.path, next.as_bytes()) {
                outcome.warnings.push(format!(
                    "完整历史修复跳过会话 {} ({}): 写入失败：{}",
                    session.id,
                    session.path.display(),
                    error
                ));
                continue;
            }
            preserve_file_mtime(&backup_path, &session.path);
            changed += 1;
            outcome.recovered_contexts += usize::from(recovered);
            outcome.changed_session_ids.insert(session.id.clone());
        }
        outcome.changed = changed;
        if backup_created {
            outcome
                .backup_dirs
                .push(backup_dir.to_string_lossy().to_string());
        }
        Ok(outcome)
    }

    fn sqlite_candidate_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let sqlite_state_db = self.codex_home.join("sqlite").join("state_5.sqlite");
        if sqlite_state_db.exists() {
            paths.push(sqlite_state_db);
        }
        let state_db = self.codex_home.join("state_5.sqlite");
        if state_db.exists() {
            paths.push(state_db);
        }
        let sqlite_dir = self.codex_home.join("sqlite");
        if let Ok(entries) = fs::read_dir(sqlite_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|item| item.to_str()) else {
                    continue;
                };
                if path.is_file() && (name.ends_with(".db") || name.ends_with(".sqlite")) {
                    if paths.iter().any(|item| item == &path) {
                        continue;
                    }
                    paths.push(path);
                }
            }
        }
        paths
    }

    fn staged_thread_cleanup_db_paths(&self) -> Vec<PathBuf> {
        let mut paths = self.sqlite_candidate_paths();
        for path in self.thread_history_db_paths() {
            if !paths.iter().any(|item| item == &path) {
                paths.push(path);
            }
        }
        paths
    }

    fn thread_history_db_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.codex_home) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|item| item.to_str()) else {
                    continue;
                };
                if path.is_file()
                    && name.starts_with("thread_history_")
                    && (name.ends_with(".sqlite") || name.ends_with(".db"))
                {
                    paths.push(path);
                }
            }
        }
        paths.sort();
        paths
    }

    fn repair_session_index(&self, sessions: &[SessionRepairRecord]) -> Result<usize, String> {
        if sessions.is_empty() {
            return Ok(0);
        }
        let path = self.codex_home.join("session_index.jsonl");
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let existing_ids = existing
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|value| read_string(&value, "id"))
            .collect::<HashSet<_>>();
        let mut additions = Vec::new();
        for session in sessions {
            if existing_ids.contains(&session.id) {
                continue;
            }
            let relative_path = session
                .path
                .strip_prefix(&self.codex_home)
                .unwrap_or(&session.path)
                .to_string_lossy()
                .to_string();
            additions.push(serde_json::json!({
                "id": session.id,
                "title": session.title,
                "rollout_path": relative_path,
                "updated_at": session.updated_at,
                "updated_at_ms": session.updated_at * 1000
            }));
        }
        if additions.is_empty() {
            return Ok(0);
        }
        let backup_dir = visibility_backup_dir();
        fs::create_dir_all(&backup_dir)
            .map_err(|error| format!("创建会话索引备份失败: {}", error))?;
        if path.exists() {
            let _ = fs::copy(&path, backup_dir.join("session_index.jsonl"));
        }
        let mut next = existing;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        for item in &additions {
            next.push_str(
                &serde_json::to_string(item)
                    .map_err(|error| format!("序列化 session_index 失败: {}", error))?,
            );
            next.push('\n');
        }
        fs::write(&path, next)
            .map_err(|error| format!("写入 session_index.jsonl 失败: {}", error))?;
        Ok(additions.len())
    }
}

#[cfg(test)]
fn repair_sqlite_db(
    db_path: &Path,
    target_provider: &str,
    sessions: Option<&[SessionRepairRecord]>,
    forced_model: Option<&str>,
) -> Result<usize, String> {
    repair_sqlite_db_with_options(db_path, target_provider, sessions, forced_model, None, false)
        .map(|(changed, _)| changed)
}

fn repair_sqlite_db_with_options(
    db_path: &Path,
    target_provider: &str,
    sessions: Option<&[SessionRepairRecord]>,
    forced_model: Option<&str>,
    metadata_cache: Option<&HashMap<String, SessionSqliteMetadata>>,
    backup_before_write: bool,
) -> Result<(usize, Option<String>), String> {
    if !db_path.exists() {
        return Ok((0, None));
    }
    let db_err = |error: rusqlite::Error| format!("修复 SQLite 失败 ({}): {}", db_path.display(), error);
    let mut connection = Connection::open(db_path).map_err(db_err)?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(db_err)?;
    if !sqlite_table_exists_with_connection(&connection, "threads")? {
        return Ok((0, None));
    }
    let columns = sqlite_thread_columns_with_connection(&connection)?;
    if !columns.contains("id") {
        return Ok((0, None));
    }

    let paginated_where = if columns.contains("history_mode") {
        sessions.and_then(|sessions| {
            let ids = sessions
                .iter()
                .filter(|session| {
                    metadata_cache
                        .and_then(|cache| cache.get(&session.id))
                        .map(|meta| meta.history_mode.as_str())
                        .unwrap_or_else(|| rollout_history_mode(&session.path))
                        == "paginated"
                })
                .map(|session| sql_quote(&session.id))
                .collect::<Vec<_>>();
            (!ids.is_empty()).then(|| {
                format!(
                    "id IN ({}) AND COALESCE(history_mode, '') <> 'paginated'",
                    ids.join(", ")
                )
            })
        })
    } else {
        None
    };
    let repaired_history_modes = match paginated_where.as_deref() {
        Some(where_clause) => connection
            .query_row(
                &format!("SELECT COUNT(*) FROM threads WHERE {where_clause}"),
                [],
                |row| row.get::<_, usize>(0),
            )
            .map_err(db_err)?,
        None => 0,
    };

    let escaped_provider = sql_quote(target_provider);
    let forced_model = forced_model.map(|model| model_for_provider(model, target_provider));
    let escaped_model = forced_model.as_deref().map(sql_quote);
    let set_clause =
        sqlite_repair_set_clause(&columns, &escaped_provider, escaped_model.as_deref());
    let where_clause = sqlite_repair_where_clause(
        &columns,
        &escaped_provider,
        escaped_model.as_deref(),
        sessions,
    );
    let before = if where_clause.is_empty() {
        0
    } else {
        connection
            .query_row(
                &format!("SELECT COUNT(*) FROM threads WHERE {where_clause}"),
                [],
                |row| row.get::<_, usize>(0),
            )
            .map_err(db_err)?
    };
    let will_update_rows = before > 0 && !set_clause.is_empty() && !where_clause.is_empty();

    let missing_sessions = match sessions {
        Some(sessions) if !sessions.is_empty() => {
            let mut stmt = connection
                .prepare("SELECT id FROM threads")
                .map_err(db_err)?;
            let existing_ids = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(db_err)?
                .collect::<rusqlite::Result<HashSet<_>>>()
                .map_err(db_err)?;
            sessions
                .iter()
                .filter(|session| !existing_ids.contains(&session.id))
                .collect::<Vec<_>>()
        }
        _ => Vec::new(),
    };

    if repaired_history_modes == 0 && !will_update_rows && missing_sessions.is_empty() {
        if before > 0 && (set_clause.is_empty() || where_clause.is_empty()) {
            return Ok((0, None));
        }
        return Ok((0, None));
    }

    let backup_dir = if backup_before_write {
        drop(connection);
        let dir = backup_sqlite_file(db_path)?;
        connection = Connection::open(db_path).map_err(db_err)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(db_err)?;
        Some(dir)
    } else {
        None
    };

    let transaction = connection.transaction().map_err(db_err)?;
    if repaired_history_modes > 0 {
        if let Some(paginated_where) = paginated_where.as_deref() {
            transaction
                .execute(
                    &format!("UPDATE threads SET history_mode = 'paginated' WHERE {paginated_where}"),
                    [],
                )
                .map_err(db_err)?;
        }
    }
    if will_update_rows {
        transaction
            .execute(
                &format!("UPDATE threads SET {set_clause} WHERE {where_clause}"),
                [],
            )
            .map_err(db_err)?;
    }
    let mut inserted = 0usize;
    for session in missing_sessions {
        let owned_metadata;
        let metadata = match metadata_cache.and_then(|cache| cache.get(&session.id)) {
            Some(cached) => cached,
            None => {
                owned_metadata = sqlite_metadata_for_session(session);
                &owned_metadata
            }
        };
        let Some(sql) = build_sqlite_insert_session_sql(
            &columns,
            session,
            metadata,
            target_provider,
            forced_model.as_deref(),
        ) else {
            continue;
        };
        transaction.execute(&sql, []).map_err(db_err)?;
        inserted += 1;
    }
    transaction.commit().map_err(db_err)?;

    Ok((
        repaired_history_modes + if will_update_rows { before } else { 0 } + inserted,
        backup_dir,
    ))
}

fn sqlite_register_session_row(
    db_path: &Path,
    target_provider: &str,
    session: &SessionRepairRecord,
) -> Result<bool, String> {
    if !db_path.exists() {
        return Ok(false);
    }
    let db_err =
        |error: rusqlite::Error| format!("修复 SQLite 失败 ({}): {}", db_path.display(), error);
    let connection = Connection::open(db_path).map_err(db_err)?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(db_err)?;
    if !sqlite_table_exists_with_connection(&connection, "threads")? {
        return Ok(false);
    }
    let columns = sqlite_thread_columns_with_connection(&connection)?;
    if !columns.contains("id") {
        return Ok(false);
    }
    let existing: usize = connection
        .query_row(
            "SELECT COUNT(*) FROM threads WHERE id = ?1",
            params![session.id],
            |row| row.get(0),
        )
        .map_err(db_err)?;
    if existing > 0 {
        return Ok(true);
    }
    let metadata = sqlite_metadata_for_session(session);
    let Some(sql) = build_sqlite_insert_session_sql(
        &columns,
        session,
        &metadata,
        target_provider,
        None,
    ) else {
        return Ok(false);
    };
    connection.execute(&sql, []).map_err(db_err)?;
    let count: usize = connection
        .query_row(
            "SELECT COUNT(*) FROM threads WHERE id = ?1",
            params![session.id],
            |row| row.get(0),
        )
        .map_err(db_err)?;
    Ok(count > 0)
}

fn sqlite_thread_columns_with_connection(
    connection: &Connection,
) -> Result<HashSet<String>, String> {
    sqlite_table_columns_with_connection(connection, "threads")
}

fn sqlite_table_columns_with_connection(
    connection: &Connection,
    table: &str,
) -> Result<HashSet<String>, String> {
    let mut statement = connection
        .prepare(&format!(
            "SELECT name FROM pragma_table_info({})",
            sql_quote(table)
        ))
        .map_err(|error| format!("读取会话 SQLite 表结构失败: {}", error))?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| format!("查询会话 SQLite 表结构失败: {}", error))?;
    columns
        .collect::<rusqlite::Result<HashSet<_>>>()
        .map_err(|error| format!("解析会话 SQLite 表结构失败: {}", error))
}

fn sqlite_table_exists_with_connection(
    connection: &Connection,
    table: &str,
) -> Result<bool, String> {
    connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![table],
            |row| row.get::<_, usize>(0),
        )
        .map(|count| count == 1)
        .map_err(|error| format!("检查会话 SQLite 表失败: {}", error))
}

fn sidebar_source_kind(source: &str) -> Option<String> {
    let source = source.trim();
    if source.is_empty() || source.starts_with('{') || source.starts_with('[') {
        return None;
    }
    Some(source.trim_matches('"').to_string())
}

fn sqlite_repair_set_clause(
    columns: &HashSet<String>,
    escaped_provider: &str,
    escaped_model: Option<&str>,
) -> String {
    let mut assignments = Vec::new();
    if columns.contains("model_provider") {
        assignments.push(format!("model_provider = {escaped_provider}"));
    }
    if let Some(escaped_model) = escaped_model {
        if columns.contains("model") {
            assignments.push(format!("model = {escaped_model}"));
        }
        if columns.contains("reasoning_effort") {
            assignments.push("reasoning_effort = NULL".to_string());
        }
    }
    if columns.contains("first_user_message") && columns.contains("title") {
        assignments.push(
            "first_user_message = CASE WHEN COALESCE(first_user_message, '') = '' THEN COALESCE(title, '') ELSE first_user_message END".to_string(),
        );
    }
    if columns.contains("preview") && columns.contains("title") {
        assignments.push(
            "preview = CASE WHEN COALESCE(preview, '') = '' THEN COALESCE(title, '') ELSE preview END"
                .to_string(),
        );
    }
    if columns.contains("has_user_event") && columns.contains("first_user_message") {
        assignments.push(
            if columns.contains("title") {
                "has_user_event = CASE WHEN COALESCE(first_user_message, '') <> '' OR COALESCE(title, '') <> '' THEN 1 ELSE has_user_event END"
            } else {
                "has_user_event = CASE WHEN COALESCE(first_user_message, '') <> '' THEN 1 ELSE has_user_event END"
            }
            .to_string(),
        );
    }
    if columns.contains("thread_source") && columns.contains("first_user_message") {
        assignments.push(
            if columns.contains("title") {
                "thread_source = CASE WHEN COALESCE(thread_source, '') = '' AND (COALESCE(first_user_message, '') <> '' OR COALESCE(title, '') <> '') THEN 'user' ELSE thread_source END"
            } else {
                "thread_source = CASE WHEN COALESCE(thread_source, '') = '' AND COALESCE(first_user_message, '') <> '' THEN 'user' ELSE thread_source END"
            }
            .to_string(),
        );
    }
    if columns.contains("archived") {
        assignments.push("archived = 0".to_string());
    }
    if columns.contains("archived_at") {
        assignments.push("archived_at = NULL".to_string());
    }
    assignments.join(", ")
}

fn sqlite_repair_where_clause(
    columns: &HashSet<String>,
    escaped_provider: &str,
    escaped_model: Option<&str>,
    sessions: Option<&[SessionRepairRecord]>,
) -> String {
    let mut predicates = Vec::new();
    if columns.contains("model_provider") {
        predicates.push(format!(
            "COALESCE(model_provider, '') <> {escaped_provider}"
        ));
    }
    if let Some(escaped_model) = escaped_model {
        if columns.contains("model") {
            predicates.push(format!("COALESCE(model, '') <> {escaped_model}"));
        }
        if columns.contains("reasoning_effort") {
            predicates.push("reasoning_effort IS NOT NULL".to_string());
        }
    }
    if columns.contains("first_user_message") && columns.contains("title") {
        predicates.push(
            "(COALESCE(first_user_message, '') = '' AND COALESCE(title, '') <> '')".to_string(),
        );
    }
    if columns.contains("preview") && columns.contains("title") {
        predicates.push("(COALESCE(preview, '') = '' AND COALESCE(title, '') <> '')".to_string());
    }
    if columns.contains("has_user_event") && columns.contains("first_user_message") {
        let user_text = if columns.contains("title") {
            "(COALESCE(first_user_message, '') <> '' OR COALESCE(title, '') <> '')"
        } else {
            "COALESCE(first_user_message, '') <> ''"
        };
        predicates.push(format!(
            "({user_text} AND COALESCE(has_user_event, 0) <> 1)"
        ));
    }
    if columns.contains("thread_source") && columns.contains("first_user_message") {
        let user_text = if columns.contains("title") {
            "(COALESCE(first_user_message, '') <> '' OR COALESCE(title, '') <> '')"
        } else {
            "COALESCE(first_user_message, '') <> ''"
        };
        predicates.push(format!(
            "({user_text} AND COALESCE(thread_source, '') = '')"
        ));
    }
    if columns.contains("archived") {
        predicates.push("COALESCE(archived, 0) <> 0".to_string());
    }
    if columns.contains("archived_at") {
        predicates.push("archived_at IS NOT NULL".to_string());
    }
    let base = predicates.join(" OR ");
    let Some(sessions) = sessions else {
        return base;
    };
    let ids = sessions
        .iter()
        .map(|session| sql_quote(&session.id))
        .collect::<Vec<_>>();
    if ids.is_empty() || base.is_empty() {
        return base;
    }
    format!("({base}) AND id IN ({})", ids.join(", "))
}

fn build_sqlite_insert_session_sql(
    columns: &HashSet<String>,
    session: &SessionRepairRecord,
    metadata: &SessionSqliteMetadata,
    target_provider: &str,
    forced_model: Option<&str>,
) -> Option<String> {
    let mut names = Vec::new();
    let mut values = Vec::new();
    push_sql_value(&mut names, &mut values, columns, "id", &session.id);
    push_sql_value(&mut names, &mut values, columns, "title", &session.title);
    push_sql_value(
        &mut names,
        &mut values,
        columns,
        "model_provider",
        target_provider,
    );
    if let Some(model) = forced_model {
        let model = model_for_provider(model, target_provider);
        push_sql_value(&mut names, &mut values, columns, "model", &model);
    }
    push_sql_value(
        &mut names,
        &mut values,
        columns,
        "first_user_message",
        &session.title,
    );
    push_sql_value(&mut names, &mut values, columns, "preview", &session.title);
    push_sql_value(
        &mut names,
        &mut values,
        columns,
        "source",
        &metadata.source,
    );
    push_sql_value(&mut names, &mut values, columns, "cwd", &metadata.cwd);
    push_sql_value(
        &mut names,
        &mut values,
        columns,
        "cli_version",
        &metadata.cli_version,
    );
    push_sql_value(
        &mut names,
        &mut values,
        columns,
        "sandbox_policy",
        &metadata.sandbox_policy,
    );
    push_sql_value(
        &mut names,
        &mut values,
        columns,
        "approval_mode",
        &metadata.approval_mode,
    );
    push_sql_value(
        &mut names,
        &mut values,
        columns,
        "history_mode",
        &metadata.history_mode,
    );
    push_sql_value(&mut names, &mut values, columns, "thread_source", "user");
    if columns.contains("has_user_event") {
        names.push("has_user_event".to_string());
        values.push("1".to_string());
    }
    push_sql_i64(
        &mut names,
        &mut values,
        columns,
        "created_at",
        metadata.created_at,
    );
    push_sql_i64(
        &mut names,
        &mut values,
        columns,
        "created_at_ms",
        metadata.created_at.saturating_mul(1000),
    );
    if columns.contains("updated_at") {
        names.push("updated_at".to_string());
        values.push(session.updated_at.to_string());
    }
    if columns.contains("updated_at_ms") {
        names.push("updated_at_ms".to_string());
        values.push(session.updated_at.saturating_mul(1000).to_string());
    }
    if columns.contains("recency_at") {
        names.push("recency_at".to_string());
        values.push(session.updated_at.to_string());
    }
    if columns.contains("recency_at_ms") {
        names.push("recency_at_ms".to_string());
        values.push(session.updated_at.saturating_mul(1000).to_string());
    }
    if columns.contains("rollout_path") {
        names.push("rollout_path".to_string());
        values.push(sql_quote(&session.path.to_string_lossy()));
    }
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "INSERT INTO threads ({}) VALUES ({});",
        names.join(", "),
        values.join(", ")
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionSqliteMetadata {
    created_at: i64,
    source: String,
    cwd: String,
    cli_version: String,
    sandbox_policy: String,
    approval_mode: String,
    history_mode: String,
}

fn sqlite_metadata_for_session(session: &SessionRepairRecord) -> SessionSqliteMetadata {
    let mut metadata = SessionSqliteMetadata {
        created_at: session.updated_at,
        source: "cli".to_string(),
        cwd: String::new(),
        cli_version: String::new(),
        sandbox_policy: "read-only".to_string(),
        approval_mode: "on-request".to_string(),
        history_mode: "legacy".to_string(),
    };
    let Ok(file) = fs::File::open(&session.path) else {
        return metadata;
    };
    let mut checked_first_record = false;
    for line in BufReader::with_capacity(64 * 1024, file).lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        if !checked_first_record {
            checked_first_record = true;
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if value.get("type").and_then(Value::as_str) == Some("session_meta")
                    && value.get("ordinal").and_then(Value::as_u64).is_some()
                {
                    metadata.history_mode = "paginated".to_string();
                }
            }
        }
        if !line.contains("\"session_meta\"") && !line.contains("\"turn_context\"") {
            continue;
        }
        if serde_json::from_str::<SessionRecordKind>(&line)
            .is_ok_and(|header| !matches!(header.kind.as_str(), "session_meta" | "turn_context"))
        {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let item_type = value.get("type").and_then(Value::as_str);
        let Some(payload) = value.get("payload") else {
            continue;
        };
        if item_type == Some("session_meta") {
            if let Some(timestamp) = payload
                .get("timestamp")
                .and_then(Value::as_str)
                .or_else(|| value.get("timestamp").and_then(Value::as_str))
                .and_then(parse_rfc3339_timestamp)
            {
                metadata.created_at = timestamp;
            }
            if let Some(source) = payload.get("source").and_then(metadata_value_to_string) {
                metadata.source = source;
            }
            if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
                metadata.cwd = cwd.to_string();
            }
            if let Some(cli_version) = payload.get("cli_version").and_then(Value::as_str) {
                metadata.cli_version = cli_version.to_string();
            }
        } else if item_type == Some("turn_context") {
            if metadata.cwd.is_empty() {
                if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
                    metadata.cwd = cwd.to_string();
                }
            }
            if let Some(policy) = payload
                .get("permission_profile")
                .filter(|value| !value.is_null())
                .and_then(metadata_value_to_string)
                .or_else(|| {
                    payload
                        .get("sandbox_policy")
                        .and_then(metadata_value_to_string)
                })
            {
                metadata.sandbox_policy = policy;
            }
            if let Some(mode) = payload
                .get("approval_policy")
                .and_then(metadata_value_to_string)
            {
                metadata.approval_mode = mode;
            }
        }
    }
    metadata
}

fn rollout_history_mode(path: &Path) -> &'static str {
    let Ok(file) = fs::File::open(path) else {
        return "legacy";
    };
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            return "legacy";
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            return "legacy";
        };
        return if value.get("type").and_then(Value::as_str) == Some("session_meta")
            && value.get("ordinal").and_then(Value::as_u64).is_some()
        {
            "paginated"
        } else {
            "legacy"
        };
    }
    "legacy"
}

#[derive(Deserialize)]
struct PaginatedProjectionLine<'a> {
    #[serde(borrow, rename = "type", default)]
    kind: Option<std::borrow::Cow<'a, str>>,
    #[serde(default)]
    ordinal: Option<u64>,
    #[serde(borrow, default)]
    payload: Option<PaginatedProjectionPayload<'a>>,
}

#[derive(Deserialize)]
struct PaginatedProjectionPayload<'a> {
    #[serde(borrow, rename = "type", default)]
    kind: Option<std::borrow::Cow<'a, str>>,
}

fn paginated_rollout_projection_target(
    path: &Path,
) -> Result<Option<PaginatedRolloutProjectionTarget>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("读取分页会话文件失败 ({}): {error}", path.display()))?;
    let mut first_record = true;
    let mut last_ordinal = None;
    let mut turn_count = 0usize;
    for line in BufReader::with_capacity(64 * 1024, file).lines() {
        let line =
            line.map_err(|error| format!("读取分页会话记录失败 ({}): {error}", path.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        if line.as_bytes().iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
            return Err(format!(
                "解析分页会话记录失败 ({}): 非 JSON 对象记录",
                path.display()
            ));
        }
        let value = serde_json::from_str::<PaginatedProjectionLine<'_>>(&line)
            .map_err(|error| format!("解析分页会话记录失败 ({}): {error}", path.display()))?;
        if first_record {
            first_record = false;
            if value.kind.as_deref() != Some("session_meta") || value.ordinal.is_none() {
                return Ok(None);
            }
        }
        let ordinal = value
            .ordinal
            .ok_or_else(|| format!("分页会话记录缺少 ordinal ({})", path.display()))?;
        last_ordinal = Some(ordinal);
        if value.kind.as_deref() == Some("event_msg")
            && value
                .payload
                .as_ref()
                .and_then(|payload| payload.kind.as_deref())
                == Some("task_started")
        {
            turn_count = turn_count.saturating_add(1);
        }
    }
    let Some(last_ordinal) = last_ordinal else {
        return Ok(None);
    };
    let next_byte_offset = i64::try_from(
        fs::metadata(path)
            .map_err(|error| format!("读取分页会话文件大小失败 ({}): {error}", path.display()))?
            .len(),
    )
    .map_err(|_| format!("分页会话文件过大，无法重建历史投影 ({})", path.display()))?;
    let next_ordinal = last_ordinal
        .checked_add(1)
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(|| format!("分页会话 ordinal 超出范围 ({})", path.display()))?;
    Ok(Some(PaginatedRolloutProjectionTarget {
        next_byte_offset,
        next_ordinal,
        turn_count,
    }))
}

fn metadata_value_to_string(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Null => return None,
        other => other.to_string(),
    };
    (!text.trim().is_empty()).then_some(text)
}

fn parse_rfc3339_timestamp(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|timestamp| timestamp.timestamp())
}

fn push_sql_value(
    names: &mut Vec<String>,
    values: &mut Vec<String>,
    columns: &HashSet<String>,
    column: &str,
    value: &str,
) {
    if columns.contains(column) {
        names.push(column.to_string());
        values.push(sql_quote(value));
    }
}

fn push_sql_i64(
    names: &mut Vec<String>,
    values: &mut Vec<String>,
    columns: &HashSet<String>,
    column: &str,
    value: i64,
) {
    if columns.contains(column) {
        names.push(column.to_string());
        values.push(value.to_string());
    }
}

fn sqlite_provider_ids(db_path: &Path) -> Result<Vec<String>, String> {
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let db_err = |error: rusqlite::Error| format!("修复 SQLite 失败 ({}): {}", db_path.display(), error);
    let connection = Connection::open(db_path).map_err(db_err)?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(db_err)?;
    if !sqlite_table_exists_with_connection(&connection, "threads")? {
        return Ok(Vec::new());
    }
    let columns = sqlite_thread_columns_with_connection(&connection)?;
    if !columns.contains("model_provider") {
        return Ok(Vec::new());
    }
    let mut stmt = connection
        .prepare("SELECT DISTINCT model_provider FROM threads WHERE COALESCE(model_provider, '') <> ''")
        .map_err(db_err)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_err)?;
    Ok(rows
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect())
}

#[derive(Default)]
struct SqliteBackupScopeState {
    depth: usize,
    backed_up_files: HashMap<PathBuf, String>,
}

std::thread_local! {
    static ACTIVE_SQLITE_BACKUP_SCOPE: std::cell::RefCell<SqliteBackupScopeState> =
        std::cell::RefCell::new(SqliteBackupScopeState::default());
}

/// Deduplicates `backup_sqlite_file` calls within one multi-step switch or repair
/// run so multi-GB databases (e.g. `thread_history_1.sqlite`) are copied at most once.
pub(crate) struct SqliteBackupScope;

impl SqliteBackupScope {
    pub(crate) fn enter() -> Self {
        ACTIVE_SQLITE_BACKUP_SCOPE.with(|cell| {
            cell.borrow_mut().depth += 1;
        });
        Self
    }
}

impl Drop for SqliteBackupScope {
    fn drop(&mut self) {
        ACTIVE_SQLITE_BACKUP_SCOPE.with(|cell| {
            let mut state = cell.borrow_mut();
            state.depth = state.depth.saturating_sub(1);
            if state.depth == 0 {
                state.backed_up_files.clear();
            }
        });
    }
}

pub(super) fn preserve_file_mtime(reference: &Path, target: &Path) {
    let Ok(modified) = fs::metadata(reference).and_then(|meta| meta.modified()) else {
        return;
    };
    if let Ok(file) = fs::OpenOptions::new().write(true).open(target) {
        let _ = file.set_modified(modified);
    }
}

fn backup_sqlite_file(db_path: &Path) -> Result<String, String> {
    let canonical = fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf());
    let existing = ACTIVE_SQLITE_BACKUP_SCOPE.with(|cell| {
        let state = cell.borrow();
        (state.depth > 0)
            .then(|| state.backed_up_files.get(&canonical).cloned())
            .flatten()
    });
    if let Some(backup_dir) = existing {
        return Ok(backup_dir);
    }
    let backup_dir = visibility_backup_dir();
    fs::create_dir_all(&backup_dir)
        .map_err(|error| format!("创建 SQLite 备份目录失败: {}", error))?;
    let filename = db_path
        .file_name()
        .and_then(|item| item.to_str())
        .unwrap_or("state.sqlite");
    fs::copy(db_path, backup_dir.join(filename))
        .map_err(|error| format!("备份 SQLite 失败 ({}): {}", db_path.display(), error))?;
    let dir_str = backup_dir.to_string_lossy().to_string();
    ACTIVE_SQLITE_BACKUP_SCOPE.with(|cell| {
        let mut state = cell.borrow_mut();
        if state.depth > 0 {
            state.backed_up_files.insert(canonical, dir_str.clone());
        }
    });
    Ok(dir_str)
}

fn visibility_backup_dir() -> PathBuf {
    switcher_root_dir()
        .join("visibility-backups")
        .join(chrono::Utc::now().format("%Y%m%d-%H%M%S-%6f").to_string())
}

fn visibility_repair_marker_path() -> PathBuf {
    switcher_root_dir().join("session-visibility-repair.json")
}

fn session_edit_backup_dir() -> PathBuf {
    switcher_root_dir().join("session-edit-backups")
}

fn session_trash_dir(codex_home: &Path) -> PathBuf {
    switcher_root_dir()
        .join("session-trash")
        .join(short_hash(&codex_home.to_string_lossy()))
}

fn switcher_root_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = std::env::var_os("CODEX_SWITCHER_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
    {
        return path;
    }
    default_switcher_root_dir()
}

#[cfg(test)]
fn default_switcher_root_dir() -> PathBuf {
    test_switcher_root_dir()
}

#[cfg(not(test))]
fn default_switcher_root_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .join(".codex_switcher")
}

#[cfg(test)]
fn test_switcher_root_dir() -> PathBuf {
    let thread_id = format!("{:?}", std::thread::current().id())
        .chars()
        .filter(|value| value.is_ascii_alphanumeric())
        .collect::<String>();
    std::env::temp_dir()
        .join("codex-switcher-tests")
        .join(format!("{}-{}", std::process::id(), thread_id))
}

fn migrate_directory_files(from: &Path, to: &Path) {
    if !from.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(from) else {
        return;
    };
    if fs::create_dir_all(to).is_err() {
        return;
    }
    for entry in entries.flatten() {
        let source = entry.path();
        if !source.is_file() {
            continue;
        }
        let Some(file_name) = source.file_name() else {
            continue;
        };
        let target = to.join(file_name);
        if target.exists() {
            continue;
        }
        if fs::rename(&source, &target).is_err() && fs::copy(&source, &target).is_ok() {
            let _ = fs::remove_file(&source);
        }
    }
}

fn normalized_id_set(values: Option<Vec<String>>) -> Option<HashSet<String>> {
    let set = values?
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect::<HashSet<_>>();
    if set.is_empty() {
        None
    } else {
        Some(set)
    }
}

fn should_repair_default_instance(
    target_instance_id: Option<String>,
    repair_instance_ids: Option<Vec<String>>,
) -> bool {
    let is_default = |value: &str| {
        let value = value.trim();
        value.is_empty() || value == "__default__" || value == "default"
    };
    if let Some(ids) = repair_instance_ids {
        let ids = ids
            .iter()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if !ids.is_empty() && !ids.iter().any(|value| is_default(value)) {
            return false;
        }
    }
    target_instance_id
        .as_deref()
        .map(is_default)
        .unwrap_or(true)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RolloutModelCompatibilityRewriteStats {
    rewritten_model_fields: usize,
    synchronized_providers: usize,
    removed_encrypted_reasoning_items: usize,
    removed_encrypted_compaction_items: usize,
    repaired_item_ids: usize,
    repaired_compaction_metadata: usize,
}

impl RolloutModelCompatibilityRewriteStats {
    fn changed(self) -> bool {
        self.rewritten_model_fields > 0
            || self.synchronized_providers > 0
            || self.removed_encrypted_reasoning_items > 0
            || self.removed_encrypted_compaction_items > 0
            || self.repaired_item_ids > 0
            || self.repaired_compaction_metadata > 0
    }

    fn add(&mut self, other: Self) {
        self.rewritten_model_fields += other.rewritten_model_fields;
        self.synchronized_providers += other.synchronized_providers;
        self.removed_encrypted_reasoning_items += other.removed_encrypted_reasoning_items;
        self.removed_encrypted_compaction_items += other.removed_encrypted_compaction_items;
        self.repaired_item_ids += other.repaired_item_ids;
        self.repaired_compaction_metadata += other.repaired_compaction_metadata;
    }
}

/// `protected_prefix_bytes` 之前的字节原样保留：这段前缀被其他物理段的
/// `history_base` 引用，一旦长度或内容变化，Codex 就无法再拼出完整历史。
fn prepare_rollout_model_compatibility_rewrite_guarded(
    path: &Path,
    target_provider: &str,
    forced_model: Option<&str>,
    protected_prefix_bytes: u64,
) -> Result<
    Option<(
        streaming_repair::StagedRewrite,
        RolloutModelCompatibilityRewriteStats,
    )>,
    String,
> {
    let mut stats = RolloutModelCompatibilityRewriteStats::default();
    let staged = streaming_repair::stage_lines(path, |line, offset| {
        if offset < protected_prefix_bytes {
            return Ok(None);
        }
        let header = serde_json::from_slice::<SessionRecordKind>(line).ok();
        let relevant = header.is_none_or(|header| match header.kind.as_str() {
            "session_meta" | "turn_context" | "world_state" | "compacted" => true,
            "event_msg" => line
                .windows(b"thread_settings".len())
                .any(|w| w == b"thread_settings"),
            "response_item" => header.payload.is_some_and(|p| match p.kind.as_str() {
                "reasoning" => true,
                "message" | "function_call" | "custom_tool_call" => {
                    line.windows(4).any(|w| w == b"\"id\"")
                }
                _ => false,
            }),
            _ => false,
        });
        if !relevant {
            return Ok(None);
        }
        let Ok(mut value) = serde_json::from_slice::<Value>(line) else {
            return Ok(None);
        };
        if value.get("type").and_then(Value::as_str) == Some("compacted")
            && value
                .pointer("/payload/message")
                .and_then(Value::as_str)
                .is_some_and(|message| {
                    message.starts_with("Earlier messages and oversized tool outputs")
                })
        {
            return Ok(Some(Vec::new()));
        }
        let line_stats =
            rewrite_rollout_model_compatibility_value(&mut value, target_provider, forced_model);
        if !line_stats.changed() {
            return Ok(None);
        }
        stats.add(line_stats);
        if line_stats.removed_encrypted_reasoning_items > 0 {
            return Ok(Some(Vec::new()));
        }
        let mut next = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        if line.ends_with(b"\r\n") {
            next.extend_from_slice(b"\r\n");
        } else if line.ends_with(b"\n") {
            next.push(b'\n');
        }
        Ok(Some(next))
    })?;
    Ok(staged.map(|staged| (staged, stats)))
}

fn rewrite_recovery_resume_settings(
    content: &str,
    target_provider: &str,
    model: Option<&str>,
    protected_prefix_bytes: u64,
) -> Result<Option<String>, String> {
    let mut next = String::with_capacity(content.len());
    let mut offset = 0u64;
    let mut changed = false;
    for line in content.split_inclusive('\n') {
        let protected = offset < protected_prefix_bytes;
        offset = offset.saturating_add(line.len() as u64);
        if protected || line.trim().is_empty() {
            next.push_str(line);
            continue;
        }
        let mut record = serde_json::from_str(line)
            .map_err(|e| format!("会话续写设置无效，未重建上下文：{e}"))?;
        if rewrite_rollout_model_compatibility_value(&mut record, target_provider, model).changed()
        {
            next.push_str(&serde_json::to_string(&record).map_err(|e| e.to_string())?);
            if line.ends_with('\n') {
                next.push('\n');
            }
            changed = true;
        } else {
            next.push_str(line);
        }
    }
    Ok(changed.then_some(next))
}

fn rewrite_rollout_model_compatibility_value(
    value: &mut Value,
    target_provider: &str,
    forced_model: Option<&str>,
) -> RolloutModelCompatibilityRewriteStats {
    let record_type = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut stats = RolloutModelCompatibilityRewriteStats::default();
    stats.repaired_item_ids = repair_record_item_ids(value);
    stats.repaired_compaction_metadata = repair_compaction_metadata(value);

    if record_type == "response_item" {
        let should_remove = value
            .get("payload")
            .and_then(Value::as_object)
            .is_some_and(is_nonportable_encrypted_reasoning_item);
        if should_remove {
            stats.removed_encrypted_reasoning_items = 1;
            return stats;
        }
    }

    if record_type == "compacted" {
        stats.removed_encrypted_compaction_items = retain_compacted_history(value, |item| {
            !is_nonportable_encrypted_compaction_item(item)
        });
    }

    if record_type == "session_meta" {
        if let Some(payload) = value.get_mut("payload").and_then(Value::as_object_mut) {
            let needs_update = payload
                .get("model_provider")
                .and_then(Value::as_str)
                .map(|current| current != target_provider)
                .unwrap_or(true);
            if needs_update {
                payload.insert(
                    "model_provider".to_string(),
                    Value::String(target_provider.to_string()),
                );
                stats.synchronized_providers += 1;
            }
        }
    }

    let model_paths: &[&str] = match record_type.as_str() {
        "turn_context" => &[
            "/payload/model",
            "/payload/collaboration_mode/model",
            "/payload/collaboration_mode/settings/model",
        ],
        "event_msg" => &[
            "/payload/thread_settings/model",
            "/payload/thread_settings/collaboration_mode/model",
            "/payload/thread_settings/collaboration_mode/settings/model",
        ],
        "world_state" => &[
            "/payload/state/model",
            "/payload/state/collaboration_mode/model",
            "/payload/state/collaboration_mode/settings/model",
            "/payload/state/personality/model",
        ],
        "compacted" => &[
            "/payload/resume_metadata/previous_turn_settings/model",
            "/payload/resume_metadata/previous_turn_settings/collaboration_mode/model",
            "/payload/resume_metadata/previous_turn_settings/collaboration_mode/settings/model",
        ],
        _ => &[],
    };
    let forced_model = forced_model.map(|model| model_for_provider(model, target_provider));
    for pointer in model_paths {
        let Some(model) = value.pointer_mut(pointer) else {
            continue;
        };
        let Some(current) = model.as_str() else {
            continue;
        };
        let normalized = match forced_model.as_ref() {
            Some(forced) if current != forced => Some(forced.clone()),
            Some(_) => None,
            None => normalize_model_for_provider(current, target_provider),
        };
        let Some(normalized) = normalized else {
            continue;
        };
        *model = Value::String(normalized);
        stats.rewritten_model_fields += 1;
    }
    let settings_paths: &[&str] = match record_type.as_str() {
        "turn_context" => &["/payload", "/payload/collaboration_mode/settings"],
        "event_msg" => &[
            "/payload/thread_settings",
            "/payload/thread_settings/collaboration_mode/settings",
        ],
        "world_state" => &[
            "/payload/state",
            "/payload/state/collaboration_mode/settings",
        ],
        "compacted" => &[
            "/payload/resume_metadata/previous_turn_settings",
            "/payload/resume_metadata/previous_turn_settings/collaboration_mode/settings",
        ],
        _ => &[],
    };
    for path in settings_paths {
        let Some(settings) = value.pointer_mut(path).and_then(Value::as_object_mut) else {
            continue;
        };
        for key in ["model_provider_id", "model_provider"] {
            if let Some(provider) = settings.get_mut(key) {
                if provider
                    .as_str()
                    .is_some_and(|provider| provider != target_provider)
                {
                    *provider = Value::String(target_provider.to_string());
                    stats.synchronized_providers += 1;
                }
            }
        }
        if forced_model.is_some() {
            for key in ["effort", "reasoning_effort", "model_reasoning_effort"] {
                if let Some(effort) = settings.get_mut(key).filter(|effort| !effort.is_null()) {
                    *effort = Value::Null;
                    stats.rewritten_model_fields += 1;
                }
            }
        }
    }
    stats
}

fn is_nonportable_encrypted_reasoning_item(payload: &serde_json::Map<String, Value>) -> bool {
    if payload.get("type").and_then(Value::as_str) != Some("reasoning") {
        return false;
    }
    payload.contains_key("encrypted_content")
        || payload
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| id.starts_with("rs_"))
}

fn is_nonportable_encrypted_compaction_item(item: &Value) -> bool {
    let Some(item) = item.as_object() else {
        return false;
    };
    if item.get("type").and_then(Value::as_str) != Some("compaction") {
        return false;
    }
    item.contains_key("encrypted_content")
        || item
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| id.starts_with("cmp_"))
}

fn normalize_model_for_provider(model: &str, target_provider: &str) -> Option<String> {
    let model = model.trim();
    if model.is_empty() {
        return None;
    }

    if target_provider == "openai" {
        let (current_provider, model_id) = model.split_once('/')?;
        if current_provider.is_empty() || model_id.is_empty() {
            return None;
        }
        return Some(model_id.to_string());
    }

    let target_prefix = format!("{target_provider}/");
    if model.starts_with(&target_prefix) {
        return None;
    }
    let model_id = model
        .split_once('/')
        .map(|(_, model_id)| model_id)
        .unwrap_or(model);
    if model_id.is_empty() {
        return None;
    }
    Some(format!("{target_provider}/{model_id}"))
}

fn model_for_provider(model: &str, target_provider: &str) -> String {
    let model = model
        .trim()
        .split_once('/')
        .map(|(_, model_id)| model_id)
        .unwrap_or_else(|| model.trim());
    if target_provider == "openai" {
        model.to_string()
    } else {
        format!("{target_provider}/{model}")
    }
}

fn rewrite_session_meta_provider(
    content: &str,
    target_provider: &str,
    rewrite_all_meta: bool,
) -> Result<Option<String>, String> {
    let mut output = String::with_capacity(content.len());
    let mut changed = false;
    let mut handled_meta = false;

    for segment in content.split_inclusive('\n') {
        let (body, ending) = if let Some(body) = segment.strip_suffix("\r\n") {
            (body, "\r\n")
        } else if let Some(body) = segment.strip_suffix('\n') {
            (body, "\n")
        } else {
            (segment, "")
        };

        if body.trim().is_empty() || (handled_meta && !rewrite_all_meta) {
            output.push_str(segment);
            continue;
        }

        let mut value: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => {
                output.push_str(segment);
                continue;
            }
        };

        if value.get("type").and_then(Value::as_str) != Some("session_meta") {
            output.push_str(segment);
            continue;
        }

        handled_meta = true;
        let Some(payload) = value.get_mut("payload").and_then(Value::as_object_mut) else {
            output.push_str(segment);
            continue;
        };
        if payload
            .get("model_provider")
            .and_then(Value::as_str)
            .map(|value| value == target_provider)
            .unwrap_or(false)
        {
            output.push_str(segment);
            continue;
        }
        payload.insert(
            "model_provider".to_string(),
            Value::String(target_provider.to_string()),
        );
        let line = serde_json::to_string(&value)
            .map_err(|error| format!("序列化会话元数据失败: {}", error))?;
        output.push_str(&line);
        output.push_str(ending);
        changed = true;
    }

    if changed {
        Ok(Some(output))
    } else {
        Ok(None)
    }
}

fn rewrite_session_meta_cwd(content: &str, cwd: &str) -> Result<Option<String>, String> {
    let mut output = String::with_capacity(content.len() + cwd.len());
    let mut handled_meta = false;
    let mut changed = false;

    for segment in content.split_inclusive('\n') {
        let (body, ending) = if let Some(body) = segment.strip_suffix("\r\n") {
            (body, "\r\n")
        } else if let Some(body) = segment.strip_suffix('\n') {
            (body, "\n")
        } else {
            (segment, "")
        };
        if handled_meta || body.trim().is_empty() {
            output.push_str(segment);
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<Value>(body) else {
            output.push_str(segment);
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("session_meta") {
            output.push_str(segment);
            continue;
        }
        let Some(payload) = value.get_mut("payload").and_then(Value::as_object_mut) else {
            output.push_str(segment);
            continue;
        };
        handled_meta = true;
        if payload.get("cwd").and_then(Value::as_str) == Some(cwd) {
            output.push_str(segment);
            continue;
        }
        payload.insert("cwd".to_string(), Value::String(cwd.to_string()));
        let line = serde_json::to_string(&value)
            .map_err(|error| format!("序列化会话工作目录失败: {}", error))?;
        output.push_str(&line);
        output.push_str(ending);
        changed = true;
    }

    if !handled_meta {
        return Err("会话缺少可修改的 session_meta".to_string());
    }
    Ok(changed.then_some(output))
}

fn sql_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

impl SessionTurnAccumulator {
    fn new(id: String, timestamp: String, start_offset: u64) -> Self {
        Self {
            id,
            timestamp,
            start_offset,
            end_offset: start_offset,
            complete: false,
            response_messages: Vec::new(),
            fallback_user_messages: Vec::new(),
            fallback_assistant_messages: Vec::new(),
            local_image_paths: Vec::new(),
            technical_item_count: 0,
            response_item_ids: HashSet::new(),
            response_item_fingerprints: HashMap::new(),
        }
    }

    fn finish(mut self) -> Option<ParsedSessionTurn> {
        let has_user_response = self
            .response_messages
            .iter()
            .any(|message| message.role == "user");
        let has_assistant_response = self
            .response_messages
            .iter()
            .any(|message| message.role == "assistant");
        if !has_user_response {
            self.response_messages
                .append(&mut self.fallback_user_messages);
        }
        if !has_assistant_response {
            self.response_messages
                .append(&mut self.fallback_assistant_messages);
        }
        attach_local_image_paths(&mut self.response_messages, &self.local_image_paths);
        self.response_messages
            .sort_by(|left, right| left.timestamp.cmp(&right.timestamp));
        if self.response_messages.is_empty() {
            return None;
        }
        if self.timestamp.is_empty() {
            self.timestamp = self
                .response_messages
                .first()
                .map(|message| message.timestamp.clone())
                .unwrap_or_default();
        }
        Some(ParsedSessionTurn {
            public: CodexSessionTurn {
                id: self.id,
                timestamp: self.timestamp,
                messages: self.response_messages,
                technical_item_count: self.technical_item_count,
                can_delete: self.complete,
            },
            start_offset: self.start_offset,
            end_offset: self.end_offset,
            complete: self.complete,
            response_item_ids: self.response_item_ids,
            response_item_fingerprints: self.response_item_fingerprints,
        })
    }
}

fn normalize_required_session_id(session_id: &str) -> Result<String, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("会话不能为空".to_string());
    }
    Ok(session_id.to_string())
}

fn session_file_fingerprint(path: &Path) -> Result<SessionFileFingerprint, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("读取会话文件状态失败 ({}): {}", path.display(), error))?;
    Ok(SessionFileFingerprint {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

fn read_session_turn_page(
    path: &Path,
    cursor: u64,
    limit: usize,
) -> Result<(Vec<ParsedSessionTurn>, Option<u64>), String> {
    read_session_turn_page_with_mode(path, cursor, limit, SessionReadMode::Full)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionReadMode {
    Preview,
    Full,
}

// Inspect only the real record/payload types. Nested tool output may contain a
// complete replay of earlier records, including misleading task/message markers.
// Ignored fields are scanned without allocating their large strings or arrays.
#[derive(Deserialize)]
struct SessionRecordKind {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default, deserialize_with = "deserialize_session_payload_kind")]
    payload: Option<SessionPayloadKind>,
}

#[derive(Deserialize)]
struct SessionPayloadKind {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    role: Value,
}

fn deserialize_session_payload_kind<'de, D>(
    deserializer: D,
) -> Result<Option<SessionPayloadKind>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct ObjectPayload;
    impl<'de> serde::de::Visitor<'de> for ObjectPayload {
        type Value = Option<SessionPayloadKind>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a session payload object or null")
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D: serde::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_map(self)
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            SessionPayloadKind::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                .map(Some)
        }
    }
    deserializer.deserialize_option(ObjectPayload)
}

fn parse_session_preview_value(line: &[u8]) -> Option<Value> {
    let record: SessionRecordKind = serde_json::from_slice(line).ok()?;
    let payload = record.payload?;
    let visible = match record.kind.as_str() {
        "response_item" => payload.kind == "message",
        "event_msg" => matches!(
            payload.kind.as_str(),
            "task_started" | "task_complete" | "turn_aborted" | "user_message" | "agent_message"
        ),
        _ => false,
    };
    visible.then(|| serde_json::from_slice(line).ok()).flatten()
}

fn read_session_turn_page_with_mode(
    path: &Path,
    cursor: u64,
    limit: usize,
    mode: SessionReadMode,
) -> Result<(Vec<ParsedSessionTurn>, Option<u64>), String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("读取会话内容失败 ({}): {}", path.display(), error))?;
    let file_len = file
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or_default();
    if cursor > file_len {
        return Err("会话内容游标已失效，请重新打开会话".to_string());
    }
    let mut reader = BufReader::new(file);
    reader
        .seek(SeekFrom::Start(cursor))
        .map_err(|error| format!("定位会话内容失败: {}", error))?;
    let mut turns = Vec::new();
    let mut current: Option<SessionTurnAccumulator> = None;
    let mut line = Vec::new();
    let mut position = cursor;

    loop {
        line.clear();
        let line_start = position;
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("读取会话内容失败: {}", error))?;
        if read == 0 {
            break;
        }
        position = position.saturating_add(read as u64);
        let text = String::from_utf8_lossy(&line);
        let needs_parse = text.contains("task_started")
            || text.contains("task_complete")
            || text.contains("turn_aborted")
            || text.contains("response_item")
            || text.contains("user_message")
            || text.contains("agent_message");
        let value = if mode == SessionReadMode::Preview {
            parse_session_preview_value(&line)
        } else {
            needs_parse
                .then(|| serde_json::from_slice::<Value>(&line).ok())
                .flatten()
        };

        if let Some((turn_id, timestamp)) = value.as_ref().and_then(task_started_marker) {
            if let Some(previous) = current.take() {
                if let Some(turn) = previous.finish() {
                    turns.push(turn);
                }
            }
            if turns.len() >= limit {
                return Ok((turns, Some(line_start)));
            }
            let turn_id = if turn_id.is_empty() {
                format!("offset-{line_start:x}")
            } else {
                turn_id
            };
            current = Some(SessionTurnAccumulator::new(turn_id, timestamp, line_start));
            continue;
        }

        if current.is_none() {
            if let Some(value) = value.as_ref() {
                if is_visible_user_response(value) {
                    current = Some(SessionTurnAccumulator::new(
                        format!("offset-{line_start:x}"),
                        read_string(value, "timestamp").unwrap_or_default(),
                        line_start,
                    ));
                }
            }
        }

        let Some(accumulator) = current.as_mut() else {
            continue;
        };
        accumulator.end_offset = position;
        let mut handled = false;
        if let Some(value) = value.as_ref() {
            // Deletion needs complete fingerprints; a read-only preview does not.
            if mode == SessionReadMode::Full {
                if let Some((item_id, fingerprint)) = response_item_identity(value) {
                    if let Some(item_id) = item_id {
                        accumulator.response_item_ids.insert(item_id);
                    }
                    *accumulator
                        .response_item_fingerprints
                        .entry(fingerprint)
                        .or_insert(0) += 1;
                }
            }
            if let Some(message) = parse_response_message(value, line_start) {
                handled = true;
                if should_display_session_message(&message) {
                    accumulator.response_messages.push(message);
                } else {
                    accumulator.technical_item_count += 1;
                }
            } else if let Some((message, local_images)) =
                parse_event_user_message(value, line_start)
            {
                handled = true;
                accumulator.local_image_paths.extend(local_images);
                if should_display_session_message(&message) {
                    accumulator.fallback_user_messages.push(message);
                } else {
                    accumulator.technical_item_count += 1;
                }
            } else if let Some(message) = parse_event_assistant_message(value, line_start) {
                handled = true;
                accumulator.fallback_assistant_messages.push(message);
            }
        }
        if !handled && is_technical_session_line(&text) {
            accumulator.technical_item_count += 1;
        }

        if value
            .as_ref()
            .is_some_and(|value| task_finished_marker(value, accumulator.id.as_str()))
        {
            accumulator.complete = true;
            if let Some(turn) = current.take().and_then(SessionTurnAccumulator::finish) {
                turns.push(turn);
            }
            if turns.len() >= limit {
                return Ok((turns, (position < file_len).then_some(position)));
            }
        }
    }

    if let Some(turn) = current.and_then(SessionTurnAccumulator::finish) {
        turns.push(turn);
    }
    Ok((turns, None))
}

fn read_session_turn_page_desc(
    path: &Path,
    cursor: u64,
    limit: usize,
) -> Result<(Vec<ParsedSessionTurn>, Option<u64>), String> {
    let file_len = fs::metadata(path)
        .map_err(|error| format!("读取会话内容失败 ({}): {}", path.display(), error))?
        .len();
    if cursor > file_len {
        return Err("会话内容游标已失效，请重新打开会话".to_string());
    }
    if cursor == 0 {
        return Ok((Vec::new(), None));
    }

    let mut marker_limit = limit.saturating_add(1).max(2);
    loop {
        let scan = find_task_started_offsets_reverse(path, cursor, marker_limit)?;
        if scan.offsets.is_empty() {
            return read_session_turn_page_desc_legacy(path, cursor, limit);
        }
        let earliest_offset = *scan.offsets.last().unwrap_or(&0);
        let (mut turns, _) = read_session_turn_page_with_mode(
            path,
            earliest_offset,
            marker_limit,
            SessionReadMode::Preview,
        )?;
        turns.retain(|turn| turn.start_offset < cursor);
        if turns.len() > limit {
            let selected = turns.split_off(turns.len() - limit);
            let next_cursor = selected.first().map(|turn| turn.start_offset);
            let mut selected = selected;
            selected.reverse();
            return Ok((selected, next_cursor));
        }
        if scan.reached_start {
            turns.reverse();
            return Ok((turns, None));
        }
        marker_limit = marker_limit.saturating_mul(2);
        if marker_limit == usize::MAX {
            return read_session_turn_page_desc_legacy(path, cursor, limit);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ReverseTurnStartScan {
    offsets: Vec<u64>,
    reached_start: bool,
}

fn find_task_started_offsets_reverse(
    path: &Path,
    cursor: u64,
    max_count: usize,
) -> Result<ReverseTurnStartScan, String> {
    const REVERSE_READ_CHUNK_SIZE: usize = 256 * 1024;

    let mut file = fs::File::open(path)
        .map_err(|error| format!("读取会话内容失败 ({}): {}", path.display(), error))?;
    let file_len = file
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or_default();
    if cursor > file_len {
        return Err("会话内容游标已失效，请重新打开会话".to_string());
    }

    let mut position = cursor;
    // Keep fragments separately until the line is complete. Repeatedly prepending
    // each chunk to a multi-megabyte tool result makes a reverse scan quadratic.
    let mut suffix_parts: Vec<Vec<u8>> = Vec::new();
    let mut suffix_len = 0usize;
    let mut offsets = Vec::with_capacity(max_count);
    while position > 0 && offsets.len() < max_count {
        let start = position.saturating_sub(REVERSE_READ_CHUNK_SIZE as u64);
        let chunk_len =
            usize::try_from(position - start).map_err(|_| "会话内容分块长度无效".to_string())?;
        let mut chunk = vec![0u8; chunk_len];
        file.seek(SeekFrom::Start(start))
            .map_err(|error| format!("定位会话内容失败: {}", error))?;
        file.read_exact(&mut chunk)
            .map_err(|error| format!("读取会话内容失败: {}", error))?;
        let mut line_end = chunk.len();
        loop {
            let newline = chunk[..line_end].iter().rposition(|byte| *byte == b'\n');
            if newline.is_none() && start > 0 {
                suffix_len += line_end;
                suffix_parts.push(chunk[..line_end].to_vec());
                break;
            }
            let line_start = newline.map_or(0, |index| index + 1);
            let prefix = &chunk[line_start..line_end];
            let joined;
            let line = if suffix_parts.is_empty() {
                prefix
            } else {
                let mut bytes = Vec::with_capacity(prefix.len() + suffix_len);
                bytes.extend_from_slice(prefix);
                for part in suffix_parts.iter().rev() {
                    bytes.extend_from_slice(part);
                }
                joined = bytes;
                joined.as_slice()
            };
            if line_contains_task_started(line) {
                offsets.push(start.saturating_add(line_start as u64));
            }
            suffix_parts.clear();
            suffix_len = 0;
            if offsets.len() >= max_count || newline.is_none() {
                break;
            }
            line_end = newline.unwrap();
        }
        position = start;
    }

    let reached_start = position == 0 && offsets.len() < max_count;
    Ok(ReverseTurnStartScan {
        offsets,
        reached_start,
    })
}

fn line_contains_task_started(line: &[u8]) -> bool {
    // Serde's derived struct parser also accepts positional arrays. Neither a
    // root array nor a payload array is a real rollout event or a page boundary.
    line.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'{')
        && String::from_utf8_lossy(line).contains("task_started")
        && serde_json::from_slice::<SessionRecordKind>(line)
            .ok()
            .is_some_and(|record| {
                record.kind == "event_msg"
                    && record
                        .payload
                        .is_some_and(|payload| payload.kind == "task_started")
            })
}

fn read_session_turn_page_desc_legacy(
    path: &Path,
    cursor: u64,
    limit: usize,
) -> Result<(Vec<ParsedSessionTurn>, Option<u64>), String> {
    let mut recent = VecDeque::with_capacity(limit.saturating_add(1));
    let mut scan_cursor = 0u64;
    loop {
        let (page, next_cursor) =
            read_session_turn_page_with_mode(path, scan_cursor, 50, SessionReadMode::Preview)?;
        let mut reached_cursor = false;
        for turn in page {
            if turn.start_offset >= cursor {
                reached_cursor = true;
                break;
            }
            recent.push_back(turn);
            if recent.len() > limit.saturating_add(1) {
                recent.pop_front();
            }
        }
        if reached_cursor {
            break;
        }
        let Some(next_cursor) = next_cursor else {
            break;
        };
        if next_cursor <= scan_cursor || next_cursor >= cursor {
            break;
        }
        scan_cursor = next_cursor;
    }
    let has_more = recent.len() > limit;
    while recent.len() > limit {
        recent.pop_front();
    }
    let next_cursor = has_more
        .then(|| recent.front().map(|turn| turn.start_offset))
        .flatten();
    let mut turns = recent.into_iter().collect::<Vec<_>>();
    turns.reverse();
    Ok((turns, next_cursor))
}

fn task_started_marker(value: &Value) -> Option<(String, String)> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg")
        || value
            .get("payload")
            .and_then(|payload| payload.get("type"))
            .and_then(Value::as_str)
            != Some("task_started")
    {
        return None;
    }
    let payload = value.get("payload")?;
    Some((
        payload
            .get("turn_id")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_default(),
        value
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    ))
}

fn task_finished_marker(value: &Value, turn_id: &str) -> bool {
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return false;
    }
    let Some(payload) = value.get("payload") else {
        return false;
    };
    let event_type = payload.get("type").and_then(Value::as_str);
    if !matches!(event_type, Some("task_complete" | "turn_aborted")) {
        return false;
    }
    payload
        .get("turn_id")
        .and_then(Value::as_str)
        .map(|value| value == turn_id)
        .unwrap_or(true)
}

fn is_visible_user_response(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("response_item")
        && value
            .get("payload")
            .and_then(|payload| payload.get("type"))
            .and_then(Value::as_str)
            == Some("message")
        && value
            .get("payload")
            .and_then(|payload| payload.get("role"))
            .and_then(Value::as_str)
            == Some("user")
}

fn parse_response_message(value: &Value, line_offset: u64) -> Option<CodexSessionMessage> {
    if value.get("type").and_then(Value::as_str) != Some("response_item") {
        return None;
    }
    let payload = value.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("message") {
        return None;
    }
    let role = payload.get("role").and_then(Value::as_str)?;
    if !matches!(role, "user" | "assistant") {
        return None;
    }
    let timestamp = value
        .get("timestamp")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let message_id = payload
        .get("id")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string);
    let id = message_id
        .clone()
        .unwrap_or_else(|| format!("message-{line_offset:x}"));
    let phase = payload
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut text_parts = Vec::new();
    let mut attachments = Vec::new();
    for (index, item) in payload
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
        if matches!(item_type, "input_text" | "output_text" | "text") {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    text_parts.push(text.to_string());
                }
            }
            continue;
        }
        if matches!(item_type, "input_image" | "image") {
            let data_url = item
                .get("image_url")
                .or_else(|| item.get("imageUrl"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            attachments.push(CodexSessionAttachment {
                id: format!("{line_offset:x}:{index}"),
                kind: "image".to_string(),
                name: format!("图片 {}", attachments.len() + 1),
                source_path: None,
                mime_type: data_url_mime_type(data_url),
                size_bytes: data_url_size(data_url),
                available: !data_url.is_empty(),
                inline: true,
            });
        }
    }
    let raw_text = text_parts.join("\n\n");
    attachments.extend(extract_mentioned_files(&raw_text));
    let text = if role == "user" {
        clean_user_facing_message_text(&raw_text)
    } else {
        raw_text
    };
    Some(CodexSessionMessage {
        id,
        role: role.to_string(),
        phase,
        timestamp,
        text,
        attachments,
    })
}

fn parse_event_user_message(
    value: &Value,
    line_offset: u64,
) -> Option<(CodexSessionMessage, Vec<String>)> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    let payload = value.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("user_message") {
        return None;
    }
    let raw_text = payload
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let local_images = payload
        .get("local_images")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    let attachments = extract_mentioned_files(&raw_text);
    let text = clean_user_facing_message_text(&raw_text);
    Some((
        CodexSessionMessage {
            id: payload
                .get("client_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("event-user-{line_offset:x}")),
            role: "user".to_string(),
            phase: String::new(),
            timestamp: value
                .get("timestamp")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            text,
            attachments,
        },
        local_images,
    ))
}

fn parse_event_assistant_message(value: &Value, line_offset: u64) -> Option<CodexSessionMessage> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    let payload = value.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("agent_message") {
        return None;
    }
    Some(CodexSessionMessage {
        id: format!("event-assistant-{line_offset:x}"),
        role: "assistant".to_string(),
        phase: payload
            .get("phase")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        timestamp: value
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        text: payload
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        attachments: Vec::new(),
    })
}

fn should_display_session_message(message: &CodexSessionMessage) -> bool {
    if message.role != "user" {
        return !message.text.trim().is_empty() || !message.attachments.is_empty();
    }
    let text = message.text.trim();
    if text.is_empty() {
        return !message.attachments.is_empty();
    }
    !is_internal_session_title(text) || text.contains("My request") || text.contains("我的请求")
}

fn clean_user_facing_message_text(text: &str) -> String {
    let source = extract_user_request_text(text).unwrap_or_else(|| text.to_string());
    let normalized = source.trim().to_lowercase();
    if normalized.starts_with("<recommended_plugins>")
        || normalized.starts_with("here is a list of plugins that are available but not installed")
    {
        return String::new();
    }
    source
        .lines()
        .filter(|line| {
            let line = line.trim();
            !line.starts_with("<image name=")
                && !line.starts_with("<file name=")
                && !line.starts_with("<audio name=")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn is_technical_session_line(line: &str) -> bool {
    !line.contains("\"type\":\"session_meta\"")
        && !line.contains("\"type\": \"session_meta\"")
        && !line.contains("\"type\":\"turn_context\"")
        && !line.contains("\"type\": \"turn_context\"")
        && !line.contains("\"type\":\"world_state\"")
        && !line.contains("\"type\": \"world_state\"")
}

fn attach_local_image_paths(messages: &mut [CodexSessionMessage], paths: &[String]) {
    let mut path_index = 0usize;
    for message in messages.iter_mut().filter(|message| message.role == "user") {
        for attachment in message
            .attachments
            .iter_mut()
            .filter(|attachment| attachment.kind == "image" && attachment.inline)
        {
            let Some(path) = paths.get(path_index) else {
                break;
            };
            attachment.source_path = Some(path.clone());
            attachment.name = Path::new(path)
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("图片")
                .to_string();
            path_index += 1;
        }
        deduplicate_message_attachments(&mut message.attachments);
    }
    if path_index >= paths.len() {
        return;
    }
    let Some(message) = messages
        .iter_mut()
        .rev()
        .find(|message| message.role == "user")
    else {
        return;
    };
    for path in &paths[path_index..] {
        message.attachments.push(file_attachment(path, None));
    }
    deduplicate_message_attachments(&mut message.attachments);
}

fn deduplicate_message_attachments(attachments: &mut Vec<CodexSessionAttachment>) {
    let mut seen = HashSet::new();
    attachments.retain(|attachment| {
        let key = attachment
            .source_path
            .clone()
            .unwrap_or_else(|| attachment.id.clone());
        seen.insert(key)
    });
}

fn extract_mentioned_files(text: &str) -> Vec<CodexSessionAttachment> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("## ")?;
            let (name, source_path) = line.rsplit_once(": ")?;
            let source_path = source_path.trim();
            if source_path.is_empty() || !Path::new(source_path).is_absolute() {
                return None;
            }
            Some(file_attachment(source_path, Some(name.trim())))
        })
        .collect()
}

fn file_attachment(source_path: &str, preferred_name: Option<&str>) -> CodexSessionAttachment {
    let path = Path::new(source_path);
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let kind = if matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg"
    ) {
        "image"
    } else if matches!(extension.as_str(), "mp3" | "wav" | "m4a" | "aac" | "ogg") {
        "audio"
    } else {
        "file"
    };
    CodexSessionAttachment {
        id: format!("file-{}", short_hash(source_path)),
        kind: kind.to_string(),
        name: preferred_name
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| {
                path.file_name()
                    .and_then(|value| value.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "附件".to_string()),
        source_path: Some(source_path.to_string()),
        mime_type: None,
        size_bytes: fs::metadata(path)
            .map(|metadata| metadata.len())
            .unwrap_or_default(),
        available: path.is_file(),
        inline: false,
    }
}

fn data_url_mime_type(data_url: &str) -> Option<String> {
    data_url
        .strip_prefix("data:")
        .and_then(|value| value.split_once(';').map(|(mime, _)| mime))
        .filter(|mime| !mime.trim().is_empty())
        .map(str::to_string)
}

fn data_url_size(data_url: &str) -> u64 {
    let encoded_len = data_url
        .split_once(',')
        .map(|(_, encoded)| encoded.len())
        .unwrap_or_default();
    (encoded_len.saturating_mul(3) / 4) as u64
}

fn response_item_identity(value: &Value) -> Option<(Option<String>, String)> {
    if value.get("type").and_then(Value::as_str) != Some("response_item") {
        return None;
    }
    let payload = value.get("payload")?;
    let id = payload
        .get("id")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string);
    Some((id, response_item_payload_fingerprint(payload)?))
}

fn response_item_payload_fingerprint(payload: &Value) -> Option<String> {
    let mut normalized = payload.clone();
    normalized.as_object_mut()?.remove("id");
    let serialized = serde_json::to_vec(&normalized).ok()?;
    Some(hex_sha256(&serialized))
}

fn hex_sha256(content: &[u8]) -> String {
    Sha256::digest(content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read_session_asset(path: &Path, asset_id: &str) -> Result<CodexSessionAsset, String> {
    let (offset, content_index) = asset_id
        .trim()
        .split_once(':')
        .ok_or_else(|| "无效的会话附件标识".to_string())?;
    let offset = u64::from_str_radix(offset, 16).map_err(|_| "无效的会话附件位置".to_string())?;
    let content_index = content_index
        .parse::<usize>()
        .map_err(|_| "无效的会话附件序号".to_string())?;
    let file = fs::File::open(path).map_err(|error| format!("读取会话附件失败: {}", error))?;
    let file_len = file
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or_default();
    if offset >= file_len {
        return Err("会话附件位置已失效，请刷新后重试".to_string());
    }
    let mut reader = BufReader::new(file);
    reader
        .seek(SeekFrom::Start(offset))
        .map_err(|error| format!("定位会话附件失败: {}", error))?;
    let mut line = Vec::new();
    reader
        .read_until(b'\n', &mut line)
        .map_err(|error| format!("读取会话附件失败: {}", error))?;
    let value: Value =
        serde_json::from_slice(&line).map_err(|error| format!("解析会话附件失败: {}", error))?;
    let item = value
        .get("payload")
        .and_then(|payload| payload.get("content"))
        .and_then(Value::as_array)
        .and_then(|content| content.get(content_index))
        .ok_or_else(|| "会话附件不存在".to_string())?;
    let data_url = item
        .get("image_url")
        .or_else(|| item.get("imageUrl"))
        .or_else(|| item.get("audio_url"))
        .or_else(|| item.get("audioUrl"))
        .and_then(Value::as_str)
        .filter(|value| value.starts_with("data:"))
        .ok_or_else(|| "该附件不是可预览的内嵌资源".to_string())?
        .to_string();
    Ok(CodexSessionAsset {
        mime_type: data_url_mime_type(&data_url)
            .unwrap_or_else(|| "application/octet-stream".to_string()),
        size_bytes: data_url_size(&data_url),
        data_url,
    })
}

fn find_session_turn(path: &Path, turn_id: &str) -> Result<(ParsedSessionTurn, bool), String> {
    let mut cursor = 0u64;
    let mut found = None;
    loop {
        let (turns, next_cursor) = read_session_turn_page(path, cursor, 50)?;
        if let Some(turn) = turns.into_iter().find(|turn| turn.public.id == turn_id) {
            found = Some(turn);
        }
        let Some(next_cursor) = next_cursor else {
            break;
        };
        if next_cursor <= cursor {
            break;
        }
        cursor = next_cursor;
    }
    let turn = found.ok_or_else(|| "要删除的对话轮次不存在，请刷新后重试".to_string())?;
    Ok((turn, session_has_open_turn(path)?))
}

fn session_has_open_turn(path: &Path) -> Result<bool, String> {
    let file = fs::File::open(path).map_err(|error| format!("读取会话状态失败: {}", error))?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut open_turn_id: Option<String> = None;
    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("读取会话状态失败: {}", error))?
            == 0
        {
            break;
        }
        if !line.windows(12).any(|window| window == b"task_started")
            && !line.windows(13).any(|window| window == b"task_complete")
            && !line.windows(12).any(|window| window == b"turn_aborted")
        {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if let Some((turn_id, _)) = task_started_marker(&value) {
            open_turn_id = Some(turn_id);
        } else if open_turn_id
            .as_deref()
            .is_some_and(|turn_id| task_finished_marker(&value, turn_id))
        {
            open_turn_id = None;
        }
    }
    Ok(open_turn_id.is_some())
}

fn rewrite_session_without_turn(path: &Path, turn: &ParsedSessionTurn) -> Result<PathBuf, String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("session.jsonl");
    let tmp_path = parent.join(format!(
        ".{file_name}.turn-delete-{:016x}.tmp",
        rand::random::<u64>()
    ));
    let input = fs::File::open(path).map_err(|error| format!("读取会话失败: {}", error))?;
    let output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|error| format!("创建会话删除临时文件失败: {}", error))?;
    let mut reader = BufReader::new(input);
    let mut writer = BufWriter::new(output);
    let mut line = Vec::new();
    let mut position = 0u64;
    let result = (|| -> Result<(), String> {
        loop {
            line.clear();
            let line_start = position;
            let read = reader
                .read_until(b'\n', &mut line)
                .map_err(|error| format!("读取待删除会话失败: {}", error))?;
            if read == 0 {
                break;
            }
            position = position.saturating_add(read as u64);
            if line_start >= turn.start_offset && line_start < turn.end_offset {
                continue;
            }
            let next_line = scrub_compacted_line(
                &line,
                &turn.response_item_ids,
                &turn.response_item_fingerprints,
            )?;
            writer
                .write_all(&next_line)
                .map_err(|error| format!("写入删除后的会话失败: {}", error))?;
        }
        writer
            .flush()
            .map_err(|error| format!("刷新会话删除临时文件失败: {}", error))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|error| format!("同步会话删除临时文件失败: {}", error))?;
        Ok(())
    })();
    if let Err(error) = result {
        drop(writer);
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }
    drop(writer);
    Ok(tmp_path)
}

fn build_message_deletion_plan(
    path: &Path,
    turn: &ParsedSessionTurn,
    requested_message_ids: &HashSet<String>,
) -> Result<SessionMessageDeletionPlan, String> {
    let public_messages = turn
        .public
        .messages
        .iter()
        .filter(|message| requested_message_ids.contains(&message.id))
        .map(|message| {
            (
                message.id.clone(),
                (message.role.clone(), message.text.clone()),
            )
        })
        .collect::<HashMap<_, _>>();
    if public_messages.len() != requested_message_ids.len() {
        return Err("部分消息已不存在，请刷新会话内容后重试".to_string());
    }

    let input = fs::File::open(path).map_err(|error| format!("读取会话失败: {}", error))?;
    let mut reader = BufReader::new(input);
    let mut line = Vec::new();
    let mut position = 0u64;
    let mut line_offsets = HashSet::new();
    let mut matched_message_ids = HashSet::new();
    let mut response_item_ids = HashSet::new();
    let mut response_item_fingerprints = HashMap::new();

    loop {
        line.clear();
        let line_start = position;
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("读取待删除消息失败: {}", error))?;
        if read == 0 {
            break;
        }
        position = position.saturating_add(read as u64);
        if line_start < turn.start_offset || line_start >= turn.end_offset {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };

        if let Some(message) = parse_response_message(&value, line_start) {
            if public_messages.contains_key(&message.id) {
                matched_message_ids.insert(message.id);
                line_offsets.insert(line_start);
                if let Some((item_id, fingerprint)) = response_item_identity(&value) {
                    if let Some(item_id) = item_id {
                        response_item_ids.insert(item_id);
                    }
                    *response_item_fingerprints.entry(fingerprint).or_insert(0) += 1;
                }
            }
            continue;
        }

        let event_message = parse_event_user_message(&value, line_start)
            .map(|(message, _)| message)
            .or_else(|| parse_event_assistant_message(&value, line_start));
        let Some(event_message) = event_message else {
            continue;
        };
        let direct_match = public_messages.contains_key(&event_message.id);
        let duplicate_match = public_messages.values().any(|(role, text)| {
            role == &event_message.role && text.trim() == event_message.text.trim()
        });
        if direct_match || duplicate_match {
            if direct_match {
                matched_message_ids.insert(event_message.id.clone());
            }
            line_offsets.insert(line_start);
        }
    }

    if matched_message_ids.len() != requested_message_ids.len() {
        return Err("消息对应的会话记录已变化，请刷新后重试".to_string());
    }
    let mut message_ids = requested_message_ids.iter().cloned().collect::<Vec<_>>();
    message_ids.sort();
    Ok(SessionMessageDeletionPlan {
        message_ids,
        line_offsets,
        response_item_ids,
        response_item_fingerprints,
    })
}

fn rewrite_session_without_messages(
    path: &Path,
    plan: &SessionMessageDeletionPlan,
) -> Result<PathBuf, String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("session.jsonl");
    let tmp_path = parent.join(format!(
        ".{file_name}.message-delete-{:016x}.tmp",
        rand::random::<u64>()
    ));
    let input = fs::File::open(path).map_err(|error| format!("读取会话失败: {}", error))?;
    let output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|error| format!("创建消息删除临时文件失败: {}", error))?;
    let mut reader = BufReader::new(input);
    let mut writer = BufWriter::new(output);
    let mut line = Vec::new();
    let mut position = 0u64;
    let result = (|| -> Result<(), String> {
        loop {
            line.clear();
            let line_start = position;
            let read = reader
                .read_until(b'\n', &mut line)
                .map_err(|error| format!("读取待删除消息失败: {}", error))?;
            if read == 0 {
                break;
            }
            position = position.saturating_add(read as u64);
            if plan.line_offsets.contains(&line_start) {
                continue;
            }
            let next_line = scrub_compacted_line(
                &line,
                &plan.response_item_ids,
                &plan.response_item_fingerprints,
            )?;
            writer
                .write_all(&next_line)
                .map_err(|error| format!("写入删除后的会话失败: {}", error))?;
        }
        writer
            .flush()
            .map_err(|error| format!("刷新消息删除临时文件失败: {}", error))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|error| format!("同步消息删除临时文件失败: {}", error))?;
        Ok(())
    })();
    if let Err(error) = result {
        drop(writer);
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }
    drop(writer);
    Ok(tmp_path)
}

fn restore_session_file_if_unchanged(
    path: &Path,
    backup_path: &Path,
    expected: SessionFileFingerprint,
) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("session.jsonl");
    let tmp_path = parent.join(format!(
        ".{file_name}.turn-restore-{:016x}.tmp",
        rand::random::<u64>()
    ));
    let result = (|| -> Result<(), String> {
        let input = fs::File::open(backup_path)
            .map_err(|error| format!("读取会话删除备份失败: {}", error))?;
        let output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|error| format!("创建会话恢复临时文件失败: {}", error))?;
        let mut reader = BufReader::new(input);
        let mut writer = BufWriter::new(output);
        std::io::copy(&mut reader, &mut writer)
            .map_err(|error| format!("复制会话删除备份失败: {}", error))?;
        writer
            .flush()
            .map_err(|error| format!("刷新会话恢复临时文件失败: {}", error))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|error| format!("同步会话恢复临时文件失败: {}", error))?;
        drop(writer);

        if session_file_fingerprint(path)? != expected {
            return Err("会话在恢复过程中发生了更新，本次操作已取消，请刷新后重试".to_string());
        }
        replace_file_atomic(path, &tmp_path)
            .map_err(|error| format!("恢复会话删除备份失败: {}", error))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn scrub_compacted_line(
    line: &[u8],
    response_item_ids: &HashSet<String>,
    response_item_fingerprints: &HashMap<String, usize>,
) -> Result<Vec<u8>, String> {
    if !line.windows(9).any(|window| window == b"compacted") {
        return Ok(line.to_vec());
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(line) else {
        return Ok(line.to_vec());
    };
    if value.get("type").and_then(Value::as_str) != Some("compacted") {
        return Ok(line.to_vec());
    }
    let mut removed_by_fingerprint = HashMap::<String, usize>::new();
    retain_compacted_history(&mut value, |item| {
        let id_matches = item
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| response_item_ids.contains(id));
        if id_matches {
            return false;
        }
        let Some(fingerprint) = response_item_payload_fingerprint(item) else {
            return true;
        };
        let allowed = response_item_fingerprints
            .get(&fingerprint)
            .copied()
            .unwrap_or_default();
        let removed = removed_by_fingerprint.entry(fingerprint).or_insert(0);
        if *removed < allowed {
            *removed += 1;
            false
        } else {
            true
        }
    });
    let had_newline = line.ends_with(b"\n");
    let mut serialized =
        serde_json::to_vec(&value).map_err(|error| format!("更新会话压缩历史失败: {}", error))?;
    if had_newline {
        serialized.push(b'\n');
    }
    Ok(serialized)
}

fn build_session_record_summary(
    path: &Path,
    include_titles: bool,
) -> Result<CodexSessionRecord, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("读取会话元数据失败 {}: {error}", path.display()))?;
    let header = read_session_record_header_with_title(path, include_titles)?;
    let title = header.title.unwrap_or_else(|| file_stem(path));
    let project_path = header.project_path.unwrap_or_default();
    let project_name =
        project_name_for_path(&project_path).unwrap_or_else(|| "未归属项目".to_string());
    let id = header.id.unwrap_or_else(|| session_id_for_path(path));
    let updated_at = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    let size_bytes = metadata.len();
    let approximate_tokens = usize::try_from(size_bytes.div_ceil(4)).unwrap_or(usize::MAX);
    Ok(CodexSessionRecord {
        id,
        title,
        project_name,
        project_path,
        path: path.to_string_lossy().to_string(),
        updated_at,
        message_count: None,
        char_count: None,
        approximate_tokens,
        size_bytes,
    })
}

#[derive(Default)]
struct SessionRecordHeader {
    id: Option<String>,
    title: Option<String>,
    project_path: Option<String>,
}

fn read_session_record_header(path: &Path) -> Result<SessionRecordHeader, String> {
    read_session_record_header_with_title(path, true)
}

fn read_session_record_header_with_title(
    path: &Path,
    include_title: bool,
) -> Result<SessionRecordHeader, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("读取会话失败 {}: {error}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut header = SessionRecordHeader::default();
    let mut fallback_title = None;

    loop {
        line.clear();
        let bytes_read = reader
            .read_line(&mut line)
            .map_err(|error| format!("读取会话摘要失败 {}: {error}", path.display()))?;
        if bytes_read == 0 {
            break;
        }
        let Ok(value) = serde_json::from_str::<Value>(line.trim_end()) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) == Some("session_meta") {
            if header.id.is_none() {
                header.id = extract_session_id(&line);
            }
            if header.project_path.is_none() {
                header.project_path = extract_project_path(&line);
            }
            if !include_title && header.id.is_some() {
                break;
            }
        } else if include_title {
            let title = normalize_session_title(find_text(&value));
            if is_user_message_value(&value) && title.is_some() {
                header.title = title;
            } else if fallback_title.is_none() {
                fallback_title = title;
            }
        }

        // Once the first valid user title is available, later history cannot affect
        // the list summary. Standard Codex metadata precedes the first message.
        if header.title.is_some() {
            break;
        }
    }

    if header.title.is_none() {
        header.title = fallback_title;
    }
    Ok(header)
}

fn count_session_characters(path: &Path) -> Result<usize, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("读取会话失败 {}: {error}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut total = 0usize;
    loop {
        line.clear();
        let bytes_read = reader
            .read_line(&mut line)
            .map_err(|error| format!("统计会话失败 {}: {error}", path.display()))?;
        if bytes_read == 0 {
            break;
        }
        total = total.saturating_add(line.chars().count());
    }
    Ok(total)
}

fn session_file_contains_query(path: &Path, query: &str) -> Result<bool, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("读取会话失败 {}: {error}", path.display()))?;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|error| format!("搜索会话失败 {}: {error}", path.display()))?;
        if line.to_lowercase().contains(query) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
fn copied_session_meta(
    source: &str,
    target_session_id: &str,
    target_provider: &str,
    created_at: chrono::DateTime<chrono::Utc>,
) -> Result<String, String> {
    let mut value = source
        .lines()
        .find_map(|line| {
            let value = serde_json::from_str::<Value>(line).ok()?;
            (value.get("type").and_then(Value::as_str) == Some("session_meta")).then_some(value)
        })
        .ok_or_else(|| "源会话缺少 session_meta，不能安全复制".to_string())?;
    let timestamp = created_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let object = value
        .as_object_mut()
        .ok_or_else(|| "源会话的 session_meta 格式无效".to_string())?;
    object.insert("timestamp".to_string(), Value::String(timestamp.clone()));
    object.insert("ordinal".to_string(), Value::from(0));
    let payload = object
        .get_mut("payload")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "源会话的 session_meta 缺少 payload".to_string())?;
    payload.insert(
        "id".to_string(),
        Value::String(target_session_id.to_string()),
    );
    payload.insert(
        "session_id".to_string(),
        Value::String(target_session_id.to_string()),
    );
    if payload.contains_key("thread_id") {
        payload.insert(
            "thread_id".to_string(),
            Value::String(target_session_id.to_string()),
        );
    }
    payload.insert("timestamp".to_string(), Value::String(timestamp));
    payload.insert(
        "model_provider".to_string(),
        Value::String(target_provider.to_string()),
    );
    serde_json::to_string(&value).map_err(|error| format!("生成新会话身份失败: {error}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CodexThreadForkResult {
    session_id: String,
    history_mode: String,
    project_path: String,
}

#[derive(Debug)]
struct StagedForkSource {
    session: CodexSessionRecord,
    path: PathBuf,
    projection: StagedHistoryProjection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ForkSourceSegment {
    physical_id: String,
    path: PathBuf,
    end_byte_offset: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StagedProjectionPosition {
    ordinal: u64,
    start_byte_offset: u64,
    end_byte_offset: u64,
}

#[derive(Debug, Default)]
struct StagedHistoryProjection {
    positions: HashMap<String, HashMap<u64, StagedProjectionPosition>>,
    next_byte_offset: u64,
    next_ordinal: u64,
}

#[derive(Debug, Clone)]
struct CopiedProjectionItem {
    turn_id: String,
    item_id: String,
    rollout_ordinal: i64,
    updated_at_ordinal: i64,
    created_at_ms: i64,
    item_type: String,
    item_json: String,
}

#[derive(Debug, Clone)]
struct CopiedProjectionTurn {
    turn_id: String,
    rollout_ordinal: i64,
    status: String,
    error_json: Option<String>,
    started_at: Option<i64>,
    completed_at: Option<i64>,
    duration_ms: Option<i64>,
    first_user_item_id: Option<String>,
    final_agent_item_id: Option<String>,
    rollout_byte_offset: i64,
    rollout_end_ordinal: Option<i64>,
    rollout_end_byte_offset: Option<i64>,
}

fn fork_history_modes_are_compatible(source_mode: &str, fork_mode: &str) -> bool {
    fork_mode == "paginated" || (source_mode == "legacy" && fork_mode == "legacy")
}

fn format_copy_validation_failure(
    validation_error: &str,
    rollback_attempted: bool,
    cleanup_fork_error: Option<&str>,
    cleanup_staged_error: Option<&str>,
) -> String {
    let mut message = validation_error.to_string();
    if rollback_attempted {
        match cleanup_fork_error {
            Some(error) => message.push_str(&format!("；回滚新建副本失败: {error}")),
            None => message.push_str("，本次新建副本已回滚"),
        }
    }
    if let Some(error) = cleanup_staged_error {
        message.push_str(&format!("；清理临时复制数据失败: {error}"));
    }
    message
}

fn create_staged_fork_rollout(
    source_codex_home: &Path,
    source_path: &Path,
    staged_path: &Path,
    staged_session_id: &str,
    target_project_path: &str,
    target_provider: &str,
    created_at: chrono::DateTime<chrono::Utc>,
) -> Result<StagedHistoryProjection, String> {
    let segments = fork_source_segments(source_codex_home, source_path)?;
    let parent = staged_path
        .parent()
        .ok_or_else(|| "无法定位临时会话目录".to_string())?;
    fs::create_dir_all(parent).map_err(|error| format!("创建临时会话目录失败: {error}"))?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let target = options
        .open(staged_path)
        .map_err(|error| format!("创建临时会话失败 ({}): {error}", staged_path.display()))?;
    let mut writer = BufWriter::new(target);
    let timestamp = created_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut meta = read_session_meta_value(source_path)?;
    rewrite_staged_session_meta(
        &mut meta,
        staged_session_id,
        target_project_path,
        target_provider,
        &timestamp,
    )?;
    let mut history_count = 0_u64;
    let mut written_bytes = 0_u64;
    let mut projection = StagedHistoryProjection::default();
    let mut recovery_context = LocalRecoveryContext::default();
    let write_result = (|| -> Result<(), String> {
        let encoded_meta =
            serde_json::to_vec(&meta).map_err(|error| format!("生成临时会话身份失败: {error}"))?;
        writer
            .write_all(&encoded_meta)
            .map_err(|error| format!("写入临时会话身份失败: {error}"))?;
        writer
            .write_all(b"\n")
            .map_err(|error| format!("写入临时会话失败: {error}"))?;
        written_bytes = encoded_meta.len() as u64 + 1;
        for segment in &segments {
            let source = fs::File::open(&segment.path)
                .map_err(|error| format!("读取源会话失败 ({}): {error}", segment.path.display()))?;
            let mut reader = BufReader::new(source);
            let mut consumed = 0_u64;
            let mut line = String::new();
            loop {
                line.clear();
                let read = reader
                    .read_line(&mut line)
                    .map_err(|error| format!("读取源会话记录失败: {error}"))?;
                if read == 0 {
                    break;
                }
                let next_consumed = consumed.saturating_add(read as u64);
                if segment
                    .end_byte_offset
                    .is_some_and(|end| next_consumed > end)
                {
                    break;
                }
                consumed = next_consumed;
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(mut value) = serde_json::from_str::<Value>(&line) else {
                    // An incomplete or malformed record cannot be consumed by Codex. Omitting it
                    // and assigning fresh ordinals keeps subsequent valid history usable.
                    continue;
                };
                if value.get("type").and_then(Value::as_str) == Some("session_meta") {
                    continue;
                }
                let source_ordinal = value.get("ordinal").and_then(Value::as_u64);
                let compatibility =
                    rewrite_rollout_model_compatibility_value(&mut value, target_provider, None);
                if compatibility.removed_encrypted_reasoning_items > 0 {
                    continue;
                }
                recovery_context.observe(&value);
                history_count = history_count.saturating_add(1);
                value
                    .as_object_mut()
                    .ok_or_else(|| "源会话记录格式无效".to_string())?
                    .insert("ordinal".to_string(), Value::from(history_count));
                let encoded = serde_json::to_vec(&value)
                    .map_err(|error| format!("生成临时会话记录失败: {error}"))?;
                let start_byte_offset = written_bytes;
                writer
                    .write_all(&encoded)
                    .map_err(|error| format!("写入临时会话记录失败: {error}"))?;
                writer
                    .write_all(b"\n")
                    .map_err(|error| format!("写入临时会话失败: {error}"))?;
                written_bytes = written_bytes.saturating_add(encoded.len() as u64 + 1);
                if let Some(source_ordinal) = source_ordinal {
                    projection
                        .positions
                        .entry(segment.physical_id.clone())
                        .or_default()
                        .insert(
                            source_ordinal,
                            StagedProjectionPosition {
                                ordinal: history_count,
                                start_byte_offset,
                                end_byte_offset: written_bytes,
                            },
                        );
                }
            }
        }
        if history_count == 0 {
            return Err("源会话没有可复制的历史数据".to_string());
        }
        if let Some(mut compacted) = recovery_context.build_compaction() {
            history_count = history_count.saturating_add(1);
            compacted
                .as_object_mut()
                .ok_or_else(|| "本地会话压缩记录格式无效".to_string())?
                .insert("ordinal".to_string(), Value::from(history_count));
            let encoded = serde_json::to_vec(&compacted)
                .map_err(|error| format!("生成临时会话压缩记录失败: {error}"))?;
            writer
                .write_all(&encoded)
                .map_err(|error| format!("写入临时会话压缩记录失败: {error}"))?;
            writer
                .write_all(b"\n")
                .map_err(|error| format!("写入临时会话压缩记录失败: {error}"))?;
            written_bytes = written_bytes.saturating_add(encoded.len() as u64 + 1);
        }
        writer
            .flush()
            .map_err(|error| format!("刷新临时会话失败: {error}"))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|error| format!("同步临时会话失败: {error}"))
    })();
    if let Err(error) = write_result {
        drop(writer);
        let _ = fs::remove_file(staged_path);
        return Err(error);
    }
    projection.next_byte_offset = written_bytes;
    projection.next_ordinal = history_count.saturating_add(1);
    Ok(projection)
}

fn read_session_meta_value(path: &Path) -> Result<Value, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("读取会话身份失败 ({}): {error}", path.display()))?;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|error| format!("读取会话身份失败: {error}"))?;
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) == Some("session_meta") {
            return Ok(value);
        }
    }
    Err(format!(
        "源会话缺少 session_meta，不能安全复制: {}",
        path.display()
    ))
}

fn rewrite_staged_session_meta(
    value: &mut Value,
    staged_session_id: &str,
    target_project_path: &str,
    target_provider: &str,
    timestamp: &str,
) -> Result<(), String> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| "源会话的 session_meta 格式无效".to_string())?;
    object.insert(
        "timestamp".to_string(),
        Value::String(timestamp.to_string()),
    );
    object.insert("ordinal".to_string(), Value::from(0));
    object.remove("history_base");
    object.remove("subagent_history_start_ordinal");
    let payload = object
        .get_mut("payload")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "源会话的 session_meta 缺少 payload".to_string())?;
    payload.insert(
        "id".to_string(),
        Value::String(staged_session_id.to_string()),
    );
    payload.insert(
        "session_id".to_string(),
        Value::String(staged_session_id.to_string()),
    );
    if payload.contains_key("thread_id") {
        payload.insert(
            "thread_id".to_string(),
            Value::String(staged_session_id.to_string()),
        );
    }
    payload.insert(
        "timestamp".to_string(),
        Value::String(timestamp.to_string()),
    );
    payload.insert(
        "cwd".to_string(),
        Value::String(target_project_path.to_string()),
    );
    payload.insert(
        "model_provider".to_string(),
        Value::String(target_provider.to_string()),
    );
    payload.remove("history_base");
    payload.remove("subagent_history_start_ordinal");
    Ok(())
}

pub(super) type RolloutSegmentLookup = HashMap<String, Vec<(u64, PathBuf)>>;

fn fork_source_segments(
    source_codex_home: &Path,
    source_path: &Path,
) -> Result<Vec<ForkSourceSegment>, String> {
    fork_source_segments_with_lookup(source_codex_home, source_path, None)
}

fn fork_source_segments_with_lookup(
    source_codex_home: &Path,
    source_path: &Path,
    lookup: Option<&RolloutSegmentLookup>,
) -> Result<Vec<ForkSourceSegment>, String> {
    fn collect(
        codex_home: &Path,
        path: PathBuf,
        end_byte_offset: Option<u64>,
        lookup: Option<&RolloutSegmentLookup>,
        seen: &mut HashSet<String>,
        segments: &mut Vec<ForkSourceSegment>,
    ) -> Result<(), String> {
        let meta = read_session_meta_value(&path)?;
        let payload = meta
            .get("payload")
            .and_then(Value::as_object)
            .ok_or_else(|| "源会话的 session_meta 缺少 payload".to_string())?;
        let logical_id = payload
            .get("id")
            .or_else(|| payload.get("session_id"))
            .or_else(|| payload.get("thread_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .or_else(|| {
                serde_json::to_string(&meta)
                    .ok()
                    .and_then(|s| extract_session_id(&s))
            })
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        let physical_id = physical_rollout_id(&path, &logical_id);
        if !seen.insert(physical_id.clone()) {
            return Err(format!("源会话历史引用存在循环: {physical_id}"));
        }
        let history_base = payload
            .get("history_base")
            .or_else(|| meta.get("history_base"));
        if let Some(base) = history_base.and_then(Value::as_object) {
            let parent_id = base
                .get("thread_id")
                .or_else(|| base.get("threadId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "源会话 history_base 缺少 thread_id".to_string())?;
            let parent_end = base
                .get("end_byte_offset")
                .or_else(|| base.get("endByteOffset"))
                .and_then(Value::as_u64)
                .ok_or_else(|| "源会话 history_base 缺少 end_byte_offset".to_string())?;
            let parent_path =
                find_rollout_path_with_lookup(codex_home, parent_id, parent_end, lookup)?;
            collect(
                codex_home,
                parent_path,
                Some(parent_end),
                lookup,
                seen,
                segments,
            )?;
        }
        segments.push(ForkSourceSegment {
            physical_id,
            path,
            end_byte_offset,
        });
        Ok(())
    }

    let mut seen = HashSet::new();
    let mut segments = Vec::new();
    collect(
        source_codex_home,
        source_path.to_path_buf(),
        None,
        lookup,
        &mut seen,
        &mut segments,
    )?;
    Ok(segments)
}

fn find_rollout_path_with_lookup(
    codex_home: &Path,
    rollout_id: &str,
    required_prefix: u64,
    lookup: Option<&RolloutSegmentLookup>,
) -> Result<PathBuf, String> {
    if let Some(entries) = lookup.and_then(|map| map.get(rollout_id)) {
        if let Some((_, _, path)) = entries
            .iter()
            .map(|(len, path)| (*len >= required_prefix, *len, path))
            .max_by(|left, right| {
                left.0
                    .cmp(&right.0)
                    .then_with(|| left.1.cmp(&right.1))
                    .then_with(|| left.2.cmp(right.2))
            })
        {
            return Ok(path.clone());
        }
    }
    find_rollout_path_in_store(codex_home, rollout_id, required_prefix)
}

fn find_rollout_path_in_store(
    codex_home: &Path,
    rollout_id: &str,
    required_prefix: u64,
) -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    for root in [
        codex_home.join("sessions"),
        codex_home.join("archived_sessions"),
    ] {
        for path in collect_jsonl_files(&root)? {
            let Ok(meta) = read_session_meta_value(&path) else {
                continue;
            };
            let Some(logical_id) = extract_session_id(
                &serde_json::to_string(&meta)
                    .map_err(|error| format!("解析源会话 ID 失败: {error}"))?,
            ) else {
                continue;
            };
            if physical_rollout_id(&path, &logical_id) == rollout_id {
                let len = fs::metadata(&path)
                    .map(|metadata| metadata.len())
                    .unwrap_or_default();
                candidates.push((len >= required_prefix, len, path));
            }
        }
    }
    candidates
        .into_iter()
        .max_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        })
        .map(|(_, _, path)| path)
        .ok_or_else(|| format!("源会话引用的历史底稿不存在: {rollout_id}"))
}

fn remove_staged_thread_rows(db_path: &Path, session_id: &str) -> Result<(), String> {
    if !db_path.exists() {
        return Ok(());
    }
    let mut connection = Connection::open(db_path)
        .map_err(|error| format!("打开临时会话索引失败 ({}): {error}", db_path.display()))?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| format!("设置临时会话索引等待时间失败: {error}"))?;
    let transaction = connection
        .transaction()
        .map_err(|error| format!("开启临时会话清理事务失败: {error}"))?;
    for (table, column) in [
        ("thread_items", "thread_id"),
        ("thread_turns", "thread_id"),
        ("thread_history_projection_state", "thread_id"),
        ("local_thread_catalog", "thread_id"),
        ("threads", "id"),
    ] {
        if !sqlite_table_exists_with_connection(&transaction, table)? {
            continue;
        }
        let columns = sqlite_table_columns_with_connection(&transaction, table)?;
        if !columns.contains(column) {
            continue;
        }
        transaction
            .execute(
                &format!("DELETE FROM {table} WHERE {column} = ?1"),
                params![session_id],
            )
            .map_err(|error| {
                format!(
                    "清理临时会话索引失败 ({} / {table}): {error}",
                    db_path.display()
                )
            })?;
    }
    transaction
        .commit()
        .map_err(|error| format!("提交临时会话清理失败: {error}"))
}

fn archive_staged_thread_row(
    db_path: &Path,
    session_id: &str,
    archived_path: &Path,
) -> Result<(), String> {
    if !db_path.exists() {
        return Ok(());
    }
    let mut connection = Connection::open(db_path)
        .map_err(|error| format!("打开副本历史底稿索引失败 ({}): {error}", db_path.display()))?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| format!("设置副本历史底稿索引等待时间失败: {error}"))?;
    let transaction = connection
        .transaction()
        .map_err(|error| format!("开启副本历史底稿归档事务失败: {error}"))?;
    let thread_columns = sqlite_table_columns_with_connection(&transaction, "threads")?;
    if thread_columns.contains("id") {
        let mut assignments = Vec::new();
        if thread_columns.contains("rollout_path") {
            assignments.push("rollout_path = ?2".to_string());
        }
        if thread_columns.contains("archived") {
            assignments.push("archived = 1".to_string());
        }
        if thread_columns.contains("archived_at") {
            assignments.push(format!("archived_at = {}", now_timestamp()));
        }
        if !assignments.is_empty() {
            transaction
                .execute(
                    &format!(
                        "UPDATE threads SET {} WHERE id = ?1",
                        assignments.join(", ")
                    ),
                    params![session_id, archived_path.to_string_lossy()],
                )
                .map_err(|error| {
                    format!("归档副本历史底稿线程失败 ({}): {error}", db_path.display())
                })?;
        }
    }
    let catalog_columns =
        sqlite_table_columns_with_connection(&transaction, "local_thread_catalog")?;
    if catalog_columns.contains("thread_id") {
        let local_only = if catalog_columns.contains("host_id") {
            " AND host_id = 'local'"
        } else {
            ""
        };
        transaction
            .execute(
                &format!("DELETE FROM local_thread_catalog WHERE thread_id = ?1{local_only}"),
                params![session_id],
            )
            .map_err(|error| {
                format!(
                    "隐藏副本历史底稿侧栏记录失败 ({}): {error}",
                    db_path.display()
                )
            })?;
    }
    transaction
        .commit()
        .map_err(|error| format!("提交副本历史底稿归档失败: {error}"))
}

fn normalize_copy_target_directory(project_path: &str) -> Result<String, String> {
    let project_path = project_path.trim();
    if project_path.is_empty() {
        return Err("目标工作目录不能为空".to_string());
    }
    let directory = PathBuf::from(project_path);
    if !directory.is_absolute() {
        return Err("目标工作目录必须使用绝对路径".to_string());
    }
    if !directory.is_dir() {
        return Err(format!(
            "目标工作目录不存在或不是文件夹: {}",
            directory.display()
        ));
    }
    Ok(directory.to_string_lossy().to_string())
}

fn same_existing_directory(left: &str, right: &str) -> bool {
    let left = Path::new(left);
    let right = Path::new(right);
    if !left.is_dir() || !right.is_dir() {
        return false;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

pub(crate) fn codex_cli_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        for path in [
            "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
            "/Applications/Codex.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
            "/Applications/ChatGPT.app/Contents/Resources/codex",
            "/Applications/Codex.app/Contents/Resources/codex",
        ] {
            let candidate = PathBuf::from(path);
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(desktop_dir) = crate::instances::default_desktop_app_path().parent() {
            let candidate = desktop_dir.join("resources").join("codex.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            let local_app_data = PathBuf::from(local_app_data);
            for relative in [
                ["Programs", "Codex", "resources", "codex.exe"].as_slice(),
                ["Programs", "Codex", "app", "resources", "codex.exe"].as_slice(),
                ["Codex", "resources", "codex.exe"].as_slice(),
            ] {
                let mut candidate = local_app_data.clone();
                for segment in relative {
                    candidate.push(segment);
                }
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(root) = std::env::var_os(env_key) {
                let candidate = PathBuf::from(root)
                    .join("Codex")
                    .join("resources")
                    .join("codex.exe");
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }

    PathBuf::from(if cfg!(target_os = "windows") {
        "codex.exe"
    } else {
        "codex"
    })
}

fn write_codex_app_server_request(writer: &mut impl Write, request: &Value) -> Result<(), String> {
    serde_json::to_writer(&mut *writer, request)
        .map_err(|error| format!("生成 Codex 会话复制请求失败: {error}"))?;
    writer
        .write_all(b"\n")
        .and_then(|_| writer.flush())
        .map_err(|error| format!("发送 Codex 会话复制请求失败: {error}"))
}

fn read_codex_app_server_response(
    reader: &mut impl BufRead,
    request_id: i64,
) -> Result<Value, String> {
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| format!("读取 Codex 会话复制响应失败: {error}"))?;
        if read == 0 {
            return Err("Codex 会话复制服务提前退出".to_string());
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("id").and_then(Value::as_i64) != Some(request_id) {
            continue;
        }
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Codex 会话复制失败");
            return Err(message.to_string());
        }
        return Ok(value);
    }
}

fn parse_codex_thread_fork_response(response: &Value) -> Result<CodexThreadForkResult, String> {
    let session_id = response
        .pointer("/result/thread/id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Codex 会话复制响应缺少新会话 ID".to_string())?;
    let history_mode = response
        .pointer("/result/thread/historyMode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Codex 会话复制响应缺少 history_mode".to_string())?;
    let project_path = response
        .pointer("/result/thread/cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Codex 会话复制响应缺少工作目录".to_string())?;
    Ok(CodexThreadForkResult {
        session_id: session_id.to_string(),
        history_mode: history_mode.to_string(),
        project_path: project_path.to_string(),
    })
}

fn run_codex_history_hydration(codex_home: &Path, ids: &[String]) -> Result<(), String> {
    let mut command = Command::new(codex_cli_path());
    system_command::prepare(&mut command);
    let mut child = command
        .args(["app-server", "--stdio"])
        .env("CODEX_HOME", codex_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("无法启动 Codex 分页历史重建服务：{e}"))?;
    let mut input = child.stdin.take().ok_or("历史重建服务缺少输入流")?;
    let output = child.stdout.take().ok_or("历史重建服务缺少输出流")?;
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let value = line
                .map_err(|e| e.to_string())
                .and_then(|line| serde_json::from_str::<Value>(&line).map_err(|e| e.to_string()));
            if sender.send(value).is_err() {
                break;
            }
        }
    });
    let operation = (|| {
        let mut request = |id: i64, method: &str, params: Value| -> Result<(), String> {
            write_codex_app_server_request(
                &mut input,
                &serde_json::json!({"id":id,"method":method,"params":params}),
            )?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Err("Codex 分页历史重建超时，请重试恢复".to_string());
                }
                let value = receiver.recv_timeout(remaining).map_err(|_| {
                    "Codex 分页历史重建服务无响应或已退出，请重试恢复".to_string()
                })??;
                if value.get("id").and_then(Value::as_i64) != Some(id) {
                    continue;
                }
                if let Some(error) = value.get("error") {
                    return Err(error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Codex 分页历史重建失败")
                        .to_string());
                }
                return Ok(());
            }
        };
        request(
            1,
            "initialize",
            serde_json::json!({
                "clientInfo":{"name":"codex-switcher-history-repair","version":env!("CARGO_PKG_VERSION")},
                "capabilities":{"experimentalApi":true}
            }),
        )?;
        for (index, id) in ids.iter().enumerate() {
            // Resume only reconstructs local state. Never submit a turn or user input.
            request(
                index as i64 * 2 + 2,
                "thread/resume",
                serde_json::json!({"threadId":id,"excludeTurns":true,"deferGoalContinuation":true}),
            )?;
            // Release each loaded runtime before moving to the next thread. The
            // display projection stays on disk; older CLIs may not support this.
            let _ = request(
                index as i64 * 2 + 3,
                "thread/unsubscribe",
                serde_json::json!({"threadId":id}),
            );
        }
        Ok(())
    })();
    drop(input);
    drop(receiver);
    // The runtime must finish writing its projection before the desktop reopens it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if std::time::Instant::now() >= deadline || operation.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let _ = reader.join();
    operation
}

fn run_codex_thread_fork(
    codex_home: &Path,
    source: &CodexSessionRecord,
    target_project_path: &str,
    target_provider: &str,
) -> Result<CodexThreadForkResult, String> {
    let cli_path = codex_cli_path();
    let mut command = Command::new(&cli_path);
    system_command::prepare(&mut command);
    let mut child = command
        .args(["app-server", "--stdio"])
        .env("CODEX_HOME", codex_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            format!(
                "无法启动 Codex 会话复制服务 ({}): {error}",
                cli_path.display()
            )
        })?;

    let stderr = child.stderr.take();
    let stderr_reader = std::thread::spawn(move || {
        let mut output = String::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_string(&mut output);
        }
        output
    });
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "无法连接 Codex 会话复制服务输入流".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法连接 Codex 会话复制服务输出流".to_string())?;
    let mut reader = BufReader::new(stdout);

    let operation = (|| {
        write_codex_app_server_request(
            &mut stdin,
            &serde_json::json!({
                "id": 1,
                "method": "initialize",
                "params": {
                    "clientInfo": {
                        "name": "codex-account-switcher",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": {
                        "experimentalApi": true,
                    }
                }
            }),
        )?;
        read_codex_app_server_response(&mut reader, 1)?;
        write_codex_app_server_request(
            &mut stdin,
            &serde_json::json!({
                "id": 2,
                "method": "thread/fork",
                "params": {
                    "threadId": source.id,
                    "path": source.path,
                    "cwd": target_project_path,
                    "modelProvider": target_provider,
                    "ephemeral": false,
                    "excludeTurns": true,
                    "deferGoalContinuation": true,
                }
            }),
        )?;
        let response = read_codex_app_server_response(&mut reader, 2)?;
        parse_codex_thread_fork_response(&response)
    })();

    drop(stdin);
    drop(reader);
    let status = child.wait();
    let stderr = stderr_reader.join().unwrap_or_default();
    let fork = operation?;
    let status = status.map_err(|error| format!("等待 Codex 会话复制服务退出失败: {error}"))?;
    if !status.success() {
        let detail = stderr.lines().last().unwrap_or("").trim();
        return Err(if detail.is_empty() {
            "Codex 会话复制服务异常退出".to_string()
        } else {
            format!("Codex 会话复制服务异常退出: {detail}")
        });
    }
    Ok(fork)
}

fn new_session_id() -> String {
    let mut bytes = rand::random::<[u8; 16]>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn new_session_rollout_path(
    sessions_dir: &Path,
    session_id: &str,
    created_at: chrono::DateTime<chrono::Utc>,
) -> PathBuf {
    let local_time = created_at.with_timezone(&chrono::Local);
    sessions_dir
        .join(local_time.format("%Y").to_string())
        .join(local_time.format("%m").to_string())
        .join(local_time.format("%d").to_string())
        .join(format!(
            "rollout-{}-{session_id}.jsonl",
            local_time.format("%Y-%m-%dT%H-%M-%S")
        ))
}

#[cfg(test)]
fn create_new_session_file(path: &Path, content: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "无法定位新会话目录".to_string())?;
    fs::create_dir_all(parent).map_err(|error| format!("创建新会话目录失败: {error}"))?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("创建新会话失败 ({}): {error}", path.display()))?;
    if let Err(error) = file.write_all(content).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(format!("写入新会话失败 ({}): {error}", path.display()));
    }
    Ok(())
}

fn copied_session_title(source_title: &str, copy_suffix: &str) -> String {
    let base = source_title.trim();
    let base = if base.is_empty() {
        "未命名会话"
    } else {
        base
    };
    let suffix = copy_suffix.trim();
    let suffix = if suffix.is_empty() { "副本" } else { suffix };
    let suffix = format!(" {}", suffix.chars().take(30).collect::<String>());
    let max_base_chars = 100usize.saturating_sub(suffix.chars().count());
    format!(
        "{}{suffix}",
        base.chars().take(max_base_chars).collect::<String>()
    )
}

#[cfg(test)]
fn copy_history_onto_target(source: &str, target: &str) -> Result<String, String> {
    let target_meta = target
        .lines()
        .find(|line| is_session_meta_line(line))
        .ok_or_else(|| "目标会话缺少 session_meta，不能安全复制".to_string())?;
    let source_history = source
        .lines()
        .filter(|line| !line.trim().is_empty() && !is_session_meta_line(line))
        .collect::<Vec<_>>();
    if source_history.is_empty() {
        return Err("源会话没有可复制的历史数据".to_string());
    }
    let mut output = String::with_capacity(source.len() + target_meta.len());
    output.push_str(target_meta);
    output.push('\n');
    let mut response_item_ids = HashMap::new();
    let mut next_ordinal = rollout_line_ordinal(target_meta).map(|value| value.saturating_add(1));
    let mut copied_history_count = 0usize;
    for line in source_history {
        let Some(rewritten) = rewrite_copied_history_line(line, &mut response_item_ids)? else {
            continue;
        };
        output.push_str(&align_rollout_line_ordinal(&rewritten, next_ordinal)?);
        output.push('\n');
        if let Some(ordinal) = next_ordinal.as_mut() {
            *ordinal = ordinal.saturating_add(1);
        }
        copied_history_count = copied_history_count.saturating_add(1);
    }
    if copied_history_count == 0 {
        return Err("源会话只有不可跨会话使用的加密历史，无法安全复制".to_string());
    }
    let target_session_id = extract_session_id(target_meta)
        .ok_or_else(|| "目标会话缺少有效 ID，不能重建可见历史".to_string())?;
    append_portable_history_projection(&mut output, source, &target_session_id, &mut next_ordinal)?;
    Ok(output)
}

#[cfg(test)]
fn append_portable_history_projection(
    output: &mut String,
    source: &str,
    target_session_id: &str,
    next_ordinal: &mut Option<u64>,
) -> Result<(), String> {
    let messages = portable_history_messages(source);
    let turns = portable_history_turns(messages);
    if turns.is_empty() {
        return Err("源会话没有可显示的用户与助手消息".to_string());
    }

    let context_messages = turns
        .iter()
        .flat_map(|turn| turn.iter())
        .collect::<Vec<_>>();
    let desired_context_start = context_messages.len().saturating_sub(40);
    let context_start = context_messages[..=desired_context_start]
        .iter()
        .rposition(|message| message.role == "user")
        .or_else(|| {
            context_messages
                .iter()
                .position(|message| message.role == "user")
        })
        .unwrap_or(context_messages.len());
    let replacement_history = context_messages[context_start..]
        .iter()
        .map(|message| portable_response_message_payload(message))
        .collect::<Vec<_>>();
    let compacted_timestamp = context_messages
        .last()
        .map(|message| message.timestamp.clone())
        .filter(|timestamp| !timestamp.is_empty())
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
    append_rollout_value(
        output,
        json_value_with_type(
            &compacted_timestamp,
            "compacted",
            serde_json::json!({
                "message": "",
                "replacement_history": replacement_history,
            }),
        ),
        next_ordinal,
    )?;

    for turn in turns {
        let Some(user_message) = turn.first() else {
            continue;
        };
        let user_timestamp = user_message.timestamp.clone();
        let turn_id = new_local_response_item_id();
        let started_at_ms = portable_timestamp_millis(&user_timestamp);
        append_rollout_value(
            output,
            json_value_with_type(
                &user_timestamp,
                "event_msg",
                serde_json::json!({
                    "type": "task_started",
                    "turn_id": turn_id,
                    "started_at": started_at_ms / 1_000,
                    "model_context_window": 258_400,
                    "collaboration_mode_kind": "default",
                }),
            ),
            next_ordinal,
        )?;

        let mut last_agent_message = String::new();
        let mut completed_at_ms = started_at_ms;
        for message in turn {
            completed_at_ms = portable_timestamp_millis(&message.timestamp).max(completed_at_ms);
            let item = if message.role == "user" {
                serde_json::json!({
                    "type": "UserMessage",
                    "id": new_local_response_item_id(),
                    "client_id": new_local_response_item_id(),
                    "content": [{
                        "type": "text",
                        "text": portable_message_text(&message),
                        "text_elements": [],
                    }],
                })
            } else {
                last_agent_message = portable_message_text(&message);
                serde_json::json!({
                    "type": "AgentMessage",
                    "id": new_local_response_item_id(),
                    "content": [{
                        "type": "Text",
                        "text": last_agent_message,
                    }],
                    "phase": if message.phase.is_empty() { "final_answer" } else { message.phase.as_str() },
                })
            };
            append_rollout_value(
                output,
                json_value_with_type(
                    &message.timestamp,
                    "event_msg",
                    serde_json::json!({
                        "type": "item_completed",
                        "thread_id": target_session_id,
                        "turn_id": turn_id,
                        "item": item,
                        "started_at_ms": portable_timestamp_millis(&message.timestamp),
                        "completed_at_ms": portable_timestamp_millis(&message.timestamp),
                    }),
                ),
                next_ordinal,
            )?;
        }

        append_rollout_value(
            output,
            json_value_with_type(
                &user_timestamp,
                "event_msg",
                serde_json::json!({
                    "type": "task_complete",
                    "turn_id": turn_id,
                    "last_agent_message": last_agent_message,
                    "started_at": started_at_ms / 1_000,
                    "completed_at": completed_at_ms / 1_000,
                    "duration_ms": completed_at_ms.saturating_sub(started_at_ms),
                }),
            ),
            next_ordinal,
        )?;
    }
    Ok(())
}

#[cfg(test)]
fn portable_history_messages(source: &str) -> Vec<CodexSessionMessage> {
    let mut messages = Vec::new();
    let mut line_offset = 0u64;
    for segment in source.split_inclusive('\n') {
        let body = segment.trim_end_matches(['\r', '\n']);
        if let Ok(value) = serde_json::from_str::<Value>(body) {
            if let Some(mut message) = parse_response_message(&value, line_offset) {
                if message.text.trim().is_empty() {
                    message.text = value
                        .get("payload")
                        .and_then(|payload| payload.get("content"))
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|item| item.get("text").and_then(Value::as_str))
                        .filter(|text| !text.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n");
                }
                if should_display_session_message(&message) {
                    messages.push(message);
                }
            }
        }
        line_offset = line_offset.saturating_add(segment.len() as u64);
    }
    messages
}

#[cfg(test)]
fn portable_history_turns(messages: Vec<CodexSessionMessage>) -> Vec<Vec<CodexSessionMessage>> {
    let mut turns = Vec::<Vec<CodexSessionMessage>>::new();
    for message in messages {
        if message.role == "user" {
            turns.push(vec![message]);
        } else if let Some(turn) = turns.last_mut() {
            turn.push(message);
        }
    }
    turns
}

#[cfg(test)]
fn portable_response_message_payload(message: &CodexSessionMessage) -> Value {
    let content_type = if message.role == "user" {
        "input_text"
    } else {
        "output_text"
    };
    serde_json::json!({
        "type": "message",
        "id": new_local_response_item_id(),
        "role": message.role,
        "content": [{
            "type": content_type,
            "text": portable_message_text(message),
        }],
    })
}

#[cfg(test)]
fn portable_message_text(message: &CodexSessionMessage) -> String {
    if !message.text.trim().is_empty() {
        return message.text.clone();
    }
    if message.attachments.is_empty() {
        String::new()
    } else {
        format!("[{} 个附件]", message.attachments.len())
    }
}

#[cfg(test)]
fn portable_timestamp_millis(timestamp: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .map(|value| value.timestamp_millis())
        .unwrap_or_else(|_| chrono::Utc::now().timestamp_millis())
}

fn json_value_with_type(timestamp: &str, record_type: &str, payload: Value) -> Value {
    let timestamp = if timestamp.trim().is_empty() {
        chrono::Utc::now().to_rfc3339()
    } else {
        timestamp.to_string()
    };
    serde_json::json!({
        "timestamp": timestamp,
        "type": record_type,
        "payload": payload,
    })
}

#[cfg(test)]
fn append_rollout_value(
    output: &mut String,
    mut value: Value,
    next_ordinal: &mut Option<u64>,
) -> Result<(), String> {
    if let (Some(ordinal), Some(object)) = (*next_ordinal, value.as_object_mut()) {
        object.insert("ordinal".to_string(), Value::Number(ordinal.into()));
    }
    output.push_str(
        &serde_json::to_string(&value)
            .map_err(|error| format!("生成可见会话历史失败: {}", error))?,
    );
    output.push('\n');
    if let Some(ordinal) = next_ordinal.as_mut() {
        *ordinal = ordinal.saturating_add(1);
    }
    Ok(())
}

#[cfg(test)]
fn rollout_line_ordinal(line: &str) -> Option<u64> {
    serde_json::from_str::<Value>(line)
        .ok()?
        .get("ordinal")?
        .as_u64()
}

#[cfg(test)]
fn align_rollout_line_ordinal(line: &str, ordinal: Option<u64>) -> Result<String, String> {
    let mut value = match serde_json::from_str::<Value>(line) {
        Ok(value) => value,
        Err(_) if ordinal.is_some() => {
            return Err("源会话包含无法写入分页记录的无效 JSON".to_string())
        }
        Err(_) => return Ok(line.to_string()),
    };
    let Some(object) = value.as_object_mut() else {
        if ordinal.is_some() {
            return Err("源会话包含非对象格式的分页记录".to_string());
        }
        return Ok(line.to_string());
    };
    let changed = match ordinal {
        Some(ordinal) => {
            if object.get("ordinal").and_then(Value::as_u64) == Some(ordinal) {
                false
            } else {
                object.insert("ordinal".to_string(), Value::Number(ordinal.into()));
                true
            }
        }
        None => object.remove("ordinal").is_some(),
    };
    if !changed {
        return Ok(line.to_string());
    }
    serde_json::to_string(&value).map_err(|error| format!("重写会话分页序号失败: {}", error))
}

/// 分页 rollout 首行 `session_meta.payload.history_base`：fork 出的会话用它指向父会话的不可变前缀。
///
/// Codex 读取这类会话时，把父会话 `end_ordinal_exclusive` 之前的记录当作自己的历史，
/// 因此子会话文件自身的 ordinal 必须从 `end_ordinal_exclusive` 开始接着编号（首行 session_meta
/// 就是 `end_ordinal_exclusive`），而不是从 0 开始；否则投影器会报
/// `expected ordinal N, got 0` 并永久停止，界面上只剩部分历史。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RolloutHistoryBase {
    thread_id: String,
    end_byte_offset: u64,
    end_ordinal_exclusive: u64,
}

fn rollout_history_base(session_meta: &Value) -> Option<RolloutHistoryBase> {
    if session_meta.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    let payload = session_meta.get("payload")?;
    let base = payload
        .get("history_base")
        .or_else(|| session_meta.get("history_base"))?
        .as_object()?;
    let thread_id = base
        .get("thread_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    Some(RolloutHistoryBase {
        thread_id: thread_id.to_string(),
        end_byte_offset: base.get("end_byte_offset").and_then(Value::as_u64)?,
        end_ordinal_exclusive: base.get("end_ordinal_exclusive").and_then(Value::as_u64)?,
    })
}

/// 读取 rollout 首条记录里的 history_base；非分页会话或没有 fork 来源时返回 None。
fn read_rollout_history_base(path: &Path) -> Option<RolloutHistoryBase> {
    let file = fs::File::open(path).ok()?;
    for line in BufReader::new(file).lines() {
        let line = line.ok()?;
        if line.trim().is_empty() {
            continue;
        }
        let value = serde_json::from_str::<Value>(&line).ok()?;
        return rollout_history_base(&value);
    }
    None
}

fn normalize_paginated_rollout_ordinals(content: &str) -> Result<Option<String>, String> {
    normalize_paginated_rollout_ordinals_guarded(content, 0)
}

fn normalize_paginated_rollout_ordinals_guarded(
    content: &str,
    protected_prefix_bytes: u64,
) -> Result<Option<String>, String> {
    let Some(first_record) = content.lines().find(|line| !line.trim().is_empty()) else {
        return Ok(None);
    };
    let Ok(first_value) = serde_json::from_str::<Value>(first_record) else {
        return Ok(None);
    };
    if first_value.get("type").and_then(Value::as_str) != Some("session_meta")
        || first_value.get("ordinal").and_then(Value::as_u64).is_none()
    {
        return Ok(None);
    }

    let mut output = String::with_capacity(content.len());
    // fork 出的会话从父会话的 end_ordinal_exclusive 接着编号，其余会话从 0 开始。
    let mut expected_ordinal = rollout_history_base(&first_value)
        .map(|base| base.end_ordinal_exclusive)
        .unwrap_or(0);
    let mut changed = false;
    let mut saw_session_meta = false;
    let mut offset = 0u64;
    for segment in content.split_inclusive('\n') {
        let protected = offset < protected_prefix_bytes;
        offset += segment.len() as u64;
        let (body, ending) = if let Some(body) = segment.strip_suffix("\r\n") {
            (body, "\r\n")
        } else if let Some(body) = segment.strip_suffix('\n') {
            (body, "\n")
        } else {
            (segment, "")
        };
        if body.trim().is_empty() {
            output.push_str(segment);
            continue;
        }
        let mut value = serde_json::from_str::<Value>(body).map_err(|error| {
            format!(
                "分页会话第 {} 条记录不是有效 JSON: {}",
                expected_ordinal, error
            )
        })?;
        if protected {
            output.push_str(segment);
            if let Some(ordinal) = value.get("ordinal").and_then(Value::as_u64) {
                expected_ordinal = ordinal.saturating_add(1);
            }
            saw_session_meta |= value.get("type").and_then(Value::as_str) == Some("session_meta");
            continue;
        }
        let object = value
            .as_object_mut()
            .ok_or_else(|| format!("分页会话第 {} 条记录不是 JSON 对象", expected_ordinal))?;
        if object.get("type").and_then(Value::as_str) == Some("session_meta") {
            if saw_session_meta {
                // Codex 只认首条 session_meta；后续重复的 meta 是恢复会话时误写入的
                // （通常还带着 ordinal 0），会让分页投影回退并停滞，这里直接丢弃。
                changed = true;
                continue;
            }
            saw_session_meta = true;
        }
        if object.get("ordinal").and_then(Value::as_u64) == Some(expected_ordinal) {
            output.push_str(segment);
        } else {
            object.insert(
                "ordinal".to_string(),
                Value::Number(expected_ordinal.into()),
            );
            output.push_str(
                &serde_json::to_string(&value)
                    .map_err(|error| format!("序列化会话分页记录失败: {}", error))?,
            );
            output.push_str(ending);
            changed = true;
        }
        expected_ordinal = expected_ordinal.saturating_add(1);
    }
    Ok(changed.then_some(output))
}

#[cfg(test)]
fn rewrite_copied_history_line(
    line: &str,
    response_item_ids: &mut HashMap<String, String>,
) -> Result<Option<String>, String> {
    let Ok(mut value) = serde_json::from_str::<Value>(line) else {
        return Ok(Some(line.to_string()));
    };
    let mut changed = false;
    let mut removed_opaque_compaction = false;
    match value.get("type").and_then(Value::as_str) {
        Some("response_item") => {
            let Some(payload) = value.get_mut("payload") else {
                return Ok(Some(line.to_string()));
            };
            if copied_payload_is_opaque_compaction(payload) {
                return Ok(None);
            }
            changed |= rewrite_copied_payload(payload, response_item_ids);
        }
        Some("compacted") => {
            if let Some(history) = value
                .get_mut("payload")
                .and_then(|payload| payload.get_mut("replacement_history"))
                .and_then(Value::as_array_mut)
            {
                let original_len = history.len();
                history.retain_mut(|item| {
                    if copied_payload_is_opaque_compaction(item) {
                        return false;
                    }
                    changed |= rewrite_copied_payload(item, response_item_ids);
                    true
                });
                if history.len() != original_len {
                    changed = true;
                    removed_opaque_compaction = true;
                }
            }
        }
        _ => {}
    }
    if removed_opaque_compaction
        && value.get("type").and_then(Value::as_str) == Some("compacted")
        && value
            .get("payload")
            .and_then(|payload| payload.get("replacement_history"))
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    {
        return Ok(None);
    }
    if !changed {
        return Ok(Some(line.to_string()));
    }
    serde_json::to_string(&value)
        .map(Some)
        .map_err(|error| format!("重写会话响应 ID 失败: {}", error))
}

#[cfg(test)]
fn copied_payload_is_opaque_compaction(payload: &Value) -> bool {
    payload.get("type").and_then(Value::as_str) == Some("compaction")
}

#[cfg(test)]
fn rewrite_copied_payload(
    payload: &mut Value,
    response_item_ids: &mut HashMap<String, String>,
) -> bool {
    let Some(payload) = payload.as_object_mut() else {
        return false;
    };
    // Encrypted reasoning is bound to the original response item and, for switched accounts,
    // may also be bound to the source account. Once the item receives a local ID, replaying the
    // original ciphertext makes the Responses API reject the entire copied conversation.
    let removed_encrypted_content = payload.remove("encrypted_content").is_some();
    let source_id = payload
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let item_type = payload
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if source_id.is_none() && !response_item_type_supports_id(item_type) {
        return removed_encrypted_content;
    }
    let local_id = match source_id {
        Some(source_id) => response_item_ids
            .entry(source_id)
            .or_insert_with(new_local_response_item_id)
            .clone(),
        None => new_local_response_item_id(),
    };
    payload.insert("id".to_string(), Value::String(local_id));
    true
}

#[cfg(test)]
fn new_local_response_item_id() -> String {
    // Codex assigns a prefixed ID when an item has no ID, then forwards prefixed IDs to the
    // Responses API. A non-prefixed local ID remains stable in history but is stripped from the
    // outbound request, so copied items cannot reference response objects owned by the source.
    format!("{:032x}", rand::random::<u128>())
}

#[cfg(test)]
fn response_item_type_supports_id(item_type: &str) -> bool {
    matches!(
        item_type,
        "additional_tools"
            | "message"
            | "agent_message"
            | "reasoning"
            | "local_shell_call"
            | "function_call"
            | "tool_search_call"
            | "function_call_output"
            | "custom_tool_call"
            | "custom_tool_call_output"
            | "tool_search_output"
            | "web_search_call"
            | "image_generation_call"
            | "compaction"
            | "compaction_summary"
            | "context_compaction"
    )
}

#[cfg(test)]
fn is_session_meta_line(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|value| {
            value
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .as_deref()
        == Some("session_meta")
}

fn normalize_custom_session_title(title: &str) -> Result<String, String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err("会话名称不能为空".to_string());
    }
    if title.chars().count() > 100 {
        return Err("会话名称不能超过 100 个字符".to_string());
    }
    Ok(title)
}

fn extract_session_id(content: &str) -> Option<String> {
    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("session_meta") {
            continue;
        }
        let payload = value.get("payload").and_then(Value::as_object)?;
        for key in ["id", "session_id", "thread_id"] {
            if let Some(id) = payload.get(key).and_then(Value::as_str) {
                let id = id.trim();
                if !id.is_empty() {
                    return Some(id.to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
fn extract_title(content: &str) -> Option<String> {
    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) == Some("session_meta") {
            continue;
        }
        if !is_user_message_value(&value) {
            continue;
        }
        if let Some(title) = normalize_session_title(find_text(&value)) {
            return Some(title);
        }
    }

    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) == Some("session_meta") {
            continue;
        }
        if let Some(title) = normalize_session_title(find_text(&value)) {
            return Some(title);
        }
    }
    None
}

fn normalize_session_title(text: Option<String>) -> Option<String> {
    let raw = text?;
    let source = extract_user_request_text(&raw).unwrap_or(raw);
    let visible_lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take_while(|line| !line.starts_with("<image "))
        .collect::<Vec<_>>();
    let compact = visible_lines
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if compact.is_empty() || is_internal_session_title(&compact) {
        return None;
    }
    Some(compact.chars().take(60).collect())
}

fn extract_user_request_text(text: &str) -> Option<String> {
    for marker in [
        "## My request for Codex:",
        "My request for Codex:",
        "## My request:",
        "My request:",
        "## 我的请求：",
        "## 我的请求:",
        "我的请求：",
        "我的请求:",
    ] {
        if let Some((_, after_marker)) = text.split_once(marker) {
            let cleaned = after_marker.trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn is_user_message_value(value: &Value) -> bool {
    value
        .get("payload")
        .and_then(|payload| payload.get("role"))
        .and_then(Value::as_str)
        == Some("user")
        || value.get("role").and_then(Value::as_str) == Some("user")
}

fn is_internal_session_title(text: &str) -> bool {
    let normalized = text.trim().to_lowercase();
    normalized.starts_with("<permissions instructions>")
        || normalized.starts_with("# files mentioned by the user")
        || normalized.starts_with("files mentioned by the user:")
        || (normalized.contains("codex-clipboard-") && normalized.contains("/var/folders/"))
        || normalized.starts_with("<environment_context>")
        || normalized.starts_with("<app-context>")
        || normalized.starts_with("<collaboration_mode>")
        || normalized.starts_with("<personality_spec>")
        || normalized.starts_with("<skills_instructions>")
        || normalized.starts_with("<plugins_instructions>")
        || normalized.starts_with("<recommended_plugins>")
        || normalized.starts_with("here is a list of plugins that are available but not installed")
        || normalized.starts_with("<extremely_important>")
        || normalized.starts_with("<system>")
        || normalized.starts_with("<developer>")
        || normalized.starts_with("<command-name>")
        || normalized.starts_with("<local-command-stdout>")
        || normalized.starts_with("<turn_aborted>")
        || normalized.starts_with("# agents.md instructions")
        || normalized.starts_with("knowledge cutoff:")
        || normalized.starts_with("current date:")
        || normalized.contains("filesystem sandboxing defines")
        || normalized.contains("you are codex")
        || normalized.contains("you have superpowers")
        || normalized.contains("primary agent in a team of agents")
}

fn extract_project_path(content: &str) -> Option<String> {
    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let cwd = find_string_key(&value, "cwd")
            .or_else(|| find_string_key(&value, "workspace"))
            .or_else(|| find_string_key(&value, "projectPath"))
            .or_else(|| find_string_key(&value, "workingDirectory"));
        let Some(cwd) = cwd else {
            continue;
        };
        let trimmed = cwd.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn project_name_for_path(project_path: &str) -> Option<String> {
    let project_path = project_path.trim();
    if project_path.is_empty() {
        return None;
    }
    Some(
        Path::new(project_path)
            .file_name()
            .and_then(|item| item.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| project_path.to_string()),
    )
}

fn find_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => items.iter().find_map(find_text),
        Value::Object(map) => {
            for key in ["text", "content", "message", "payload"] {
                if let Some(found) = map.get(key).and_then(find_text) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn find_string_key(value: &Value, target_key: &str) -> Option<String> {
    match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => None,
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_string_key(item, target_key)),
        Value::Object(map) => {
            if let Some(found) = map.get(target_key).and_then(Value::as_str) {
                return Some(found.to_string());
            }
            map.values()
                .find_map(|item| find_string_key(item, target_key))
        }
    }
}

fn collect_jsonl_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    collect_files(root, "jsonl")
}

fn collect_json_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    collect_files(root, "json")
}

fn collect_files(root: &Path, extension: &str) -> Result<Vec<PathBuf>, String> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in
        fs::read_dir(root).map_err(|error| format!("读取目录失败 {}: {}", root.display(), error))?
    {
        let path = entry
            .map_err(|error| format!("读取目录项失败: {}", error))?
            .path();
        if path.is_dir() {
            files.extend(collect_files(&path, extension)?);
        } else if path.extension().and_then(|item| item.to_str()) == Some(extension) {
            files.push(path);
        }
    }
    Ok(files)
}

fn session_id_for_path(path: &Path) -> String {
    let stem = file_stem(path);
    if !stem.is_empty() {
        stem
    } else {
        short_hash(&path.to_string_lossy())
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|item| item.to_str())
        .unwrap_or("session")
        .to_string()
}

fn read_string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn normalize_query(value: Option<String>) -> Option<String> {
    let trimmed = value?.trim().to_lowercase();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn short_hash(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest
        .iter()
        .map(|byte| format!("{:02x}", byte))
        .take(12)
        .collect()
}

fn desktop_project_id(root: &str) -> String {
    let mut bytes = Sha256::digest(format!("codex-switcher-project:{root}").as_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

const MAX_GENERATED_IMAGE_BYTES: usize = 100 * 1024 * 1024;

#[derive(Debug)]
struct InlineUserImagePayload {
    encoded: String,
    source_path: Option<String>,
}

#[derive(Debug)]
struct RepairedInlineUserImage {
    source_path: Option<String>,
    stable_path: Option<String>,
}

#[cfg(test)]
fn rewrite_local_image_attachments(
    content: &str,
    codex_home: &Path,
    session_id: &str,
) -> Result<(Option<String>, GeneratedImageRepairResult), String> {
    let mut result = GeneratedImageRepairResult::default();
    let mut pending_inline_images = Vec::<RepairedInlineUserImage>::new();
    let mut rewritten = String::with_capacity(content.len());
    let mut changed = false;

    for segment in content.split_inclusive('\n') {
        let (line, newline) = segment
            .strip_suffix('\n')
            .map_or((segment, ""), |line| (line, "\n"));
        let mut value = match serde_json::from_str::<Value>(line) {
            Ok(value) => value,
            Err(_) => {
                rewritten.push_str(segment);
                continue;
            }
        };
        let line_changed = rewrite_local_image_attachment_record(
            &mut value,
            codex_home,
            session_id,
            &mut pending_inline_images,
            &mut result,
        )?;

        if line_changed {
            rewritten.push_str(
                &serde_json::to_string(&value)
                    .map_err(|error| format!("序列化历史图片恢复记录失败: {error}"))?,
            );
            rewritten.push_str(newline);
            changed = true;
        } else {
            rewritten.push_str(segment);
        }
    }
    Ok((changed.then_some(rewritten), result))
}

fn rewrite_local_image_attachment_record(
    value: &mut Value,
    codex_home: &Path,
    session_id: &str,
    pending_inline_images: &mut Vec<RepairedInlineUserImage>,
    result: &mut GeneratedImageRepairResult,
) -> Result<bool, String> {
    let mut line_changed = false;
    if let Some(images) = inline_user_image_payloads(value) {
        let image_key = value
            .get("payload")
            .and_then(|payload| payload.get("id"))
            .and_then(Value::as_str)
            .filter(|value| safe_generated_image_id(value))
            .map(str::to_string)
            .unwrap_or_else(|| {
                // 同尺寸图片的头部可能完全相同，必须以完整内容生成资源标识。
                let mut digest = Sha256::new();
                for image in &images {
                    digest.update(image.encoded.len().to_le_bytes());
                    digest.update(image.encoded.as_bytes());
                }
                format!("{:x}", digest.finalize())
            });
        let mut repaired_images = Vec::with_capacity(images.len());
        for (index, image) in images.into_iter().enumerate() {
            // 已持久化的图片只检查文件头，切号时无需反复解码历史 base64。
            if let Some(extension) = encoded_generated_image_extension(&image.encoded) {
                let image_path = codex_home
                    .join("generated_images")
                    .join(session_id)
                    .join(format!("recovered-{image_key}-{index}.{extension}"));
                if generated_image_extension_from_file(&image_path) == Some(extension) {
                    result.verified += 1;
                    let stable_path = image_path.to_string_lossy().to_string();
                    if let Some(source_path) = image.source_path.as_deref() {
                        line_changed |=
                            rewrite_user_message_image_path(value, source_path, &stable_path);
                    }
                    repaired_images.push(RepairedInlineUserImage {
                        source_path: image.source_path,
                        stable_path: Some(stable_path),
                    });
                    continue;
                }
            }
            let Some((bytes, extension)) = decode_generated_image(&image.encoded) else {
                result.invalid += 1;
                repaired_images.push(RepairedInlineUserImage {
                    source_path: image.source_path,
                    stable_path: None,
                });
                continue;
            };
            let image_path = codex_home
                .join("generated_images")
                .join(session_id)
                .join(format!("recovered-{image_key}-{index}.{extension}"));
            if generated_image_extension_from_file(&image_path) != Some(extension) {
                if let Some(parent) = image_path.parent() {
                    fs::create_dir_all(parent).map_err(|error| {
                        format!("创建历史图片恢复目录失败 ({}): {error}", parent.display())
                    })?;
                }
                write_bytes_atomic(&image_path, &bytes).map_err(|error| {
                    format!("恢复历史图片失败 ({}): {error}", image_path.display())
                })?;
                result.recreated += 1;
            }
            if generated_image_extension_from_file(&image_path) != Some(extension) {
                result.invalid += 1;
                repaired_images.push(RepairedInlineUserImage {
                    source_path: image.source_path,
                    stable_path: None,
                });
                continue;
            }
            result.verified += 1;
            let stable_path = image_path.to_string_lossy().to_string();
            if let Some(source_path) = image.source_path.as_deref() {
                line_changed |= rewrite_user_message_image_path(value, source_path, &stable_path);
            }
            repaired_images.push(RepairedInlineUserImage {
                source_path: image.source_path,
                stable_path: Some(stable_path),
            });
        }
        *pending_inline_images = repaired_images;
    }

    if !pending_inline_images.is_empty()
        && value.get("type").and_then(Value::as_str) == Some("event_msg")
        && value
            .get("payload")
            .and_then(|payload| payload.get("type"))
            .and_then(Value::as_str)
            == Some("item_completed")
        && value
            .get("payload")
            .and_then(|payload| payload.get("item"))
            .and_then(|item| item.get("type"))
            .and_then(Value::as_str)
            == Some("UserMessage")
    {
        if let Some(items) = value
            .get_mut("payload")
            .and_then(|payload| payload.get_mut("item"))
            .and_then(|item| item.get_mut("content"))
            .and_then(Value::as_array_mut)
        {
            let local_images = items
                .iter_mut()
                .filter(|item| {
                    matches!(
                        item.get("type").and_then(Value::as_str),
                        Some("local_image" | "localImage")
                    )
                })
                .collect::<Vec<_>>();
            for (item, repaired) in local_images.into_iter().zip(pending_inline_images.iter()) {
                let Some(stable_path) = repaired.stable_path.as_deref() else {
                    continue;
                };
                if item.get("path").and_then(Value::as_str) != Some(stable_path) {
                    item["path"] = Value::String(stable_path.to_string());
                    line_changed = true;
                }
            }
        }
        pending_inline_images.clear();
    } else if !pending_inline_images.is_empty()
        && value.get("type").and_then(Value::as_str) == Some("event_msg")
        && value
            .get("payload")
            .and_then(|payload| payload.get("type"))
            .and_then(Value::as_str)
            == Some("user_message")
    {
        line_changed |= rewrite_event_user_message_image_paths(value, &pending_inline_images);
        pending_inline_images.clear();
    }
    Ok(line_changed)
}

fn inline_user_image_payloads(value: &Value) -> Option<Vec<InlineUserImagePayload>> {
    if value.get("type").and_then(Value::as_str) != Some("response_item") {
        return None;
    }
    let payload = value.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("message")
        || payload.get("role").and_then(Value::as_str) != Some("user")
    {
        return None;
    }
    let source_paths = inline_user_image_source_paths(payload);
    let images = payload
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| {
            matches!(
                item.get("type").and_then(Value::as_str),
                Some("input_image" | "image")
            )
        })
        .filter_map(|item| {
            item.get("image_url")
                .or_else(|| item.get("imageUrl"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .enumerate()
        .map(|(index, encoded)| InlineUserImagePayload {
            encoded,
            source_path: source_paths.get(index).cloned(),
        })
        .collect::<Vec<_>>();
    (!images.is_empty()).then_some(images)
}

fn inline_user_image_source_paths(payload: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let texts = payload
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| {
            matches!(
                item.get("type").and_then(Value::as_str),
                Some("input_text" | "text")
            )
        })
        .filter_map(|item| item.get("text").and_then(Value::as_str));
    for text in texts {
        for attachment in extract_mentioned_files(text) {
            let Some(path) = attachment
                .source_path
                .filter(|_| attachment.kind == "image")
            else {
                continue;
            };
            if seen.insert(path.clone()) {
                paths.push(path);
            }
        }
        for path in extract_image_marker_paths(text) {
            if seen.insert(path.clone()) {
                paths.push(path);
            }
        }
    }
    paths
}

fn extract_image_marker_paths(text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut remaining = text;
    while let Some(image_offset) = remaining.find("<image") {
        remaining = &remaining[image_offset + "<image".len()..];
        let Some(end_offset) = remaining.find('>') else {
            break;
        };
        let marker = &remaining[..end_offset];
        let Some(path_offset) = marker.find("path=") else {
            remaining = &remaining[end_offset + 1..];
            continue;
        };
        let quoted = &marker[path_offset + "path=".len()..];
        let Some(quote) = quoted
            .chars()
            .next()
            .filter(|quote| matches!(quote, '\'' | '"'))
        else {
            remaining = &remaining[end_offset + 1..];
            continue;
        };
        let value = &quoted[quote.len_utf8()..];
        if let Some(value_end) = value.find(quote) {
            let path = &value[..value_end];
            if Path::new(path).is_absolute() && file_attachment(path, None).kind == "image" {
                paths.push(path.to_string());
            }
        }
        remaining = &remaining[end_offset + 1..];
    }
    paths
}

fn rewrite_user_message_image_path(
    value: &mut Value,
    source_path: &str,
    stable_path: &str,
) -> bool {
    if source_path == stable_path {
        return false;
    }
    let Some(content) = value
        .get_mut("payload")
        .and_then(|payload| payload.get_mut("content"))
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    let mut changed = false;
    for item in content {
        if !matches!(
            item.get("type").and_then(Value::as_str),
            Some("input_text" | "text")
        ) {
            continue;
        }
        let Some(text) = item.get("text").and_then(Value::as_str) else {
            continue;
        };
        if !text.contains(source_path) {
            continue;
        }
        item["text"] = Value::String(text.replace(source_path, stable_path));
        changed = true;
    }
    changed
}

fn rewrite_event_user_message_image_paths(
    value: &mut Value,
    images: &[RepairedInlineUserImage],
) -> bool {
    let Some(payload) = value.get_mut("payload").and_then(Value::as_object_mut) else {
        return false;
    };

    let local_images = payload
        .get("local_images")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut replacements = images
        .iter()
        .filter_map(|image| Some((image.source_path.clone()?, image.stable_path.clone()?)))
        .collect::<Vec<_>>();
    for (index, source_path) in local_images.iter().enumerate() {
        if replacements.iter().any(|(source, _)| source == source_path) {
            continue;
        }
        let stable_path = images
            .iter()
            .find(|image| image.source_path.as_deref() == Some(source_path.as_str()))
            .or_else(|| images.get(index))
            .and_then(|image| image.stable_path.clone());
        if let Some(stable_path) = stable_path {
            replacements.push((source_path.clone(), stable_path));
        }
    }

    let mut changed = false;
    if let Some(message) = payload
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        let mut rewritten = message.clone();
        for (source_path, stable_path) in &replacements {
            if source_path != stable_path && rewritten.contains(source_path) {
                rewritten = rewritten.replace(source_path, stable_path);
            }
        }
        if rewritten != message {
            payload.insert("message".to_string(), Value::String(rewritten));
            changed = true;
        }
    }

    let Some(local_images) = payload
        .get_mut("local_images")
        .and_then(Value::as_array_mut)
    else {
        return changed;
    };
    for item in local_images {
        let Some(source_path) = item.as_str() else {
            continue;
        };
        let Some((_, stable_path)) = replacements
            .iter()
            .find(|(source, _)| source == source_path)
        else {
            continue;
        };
        if source_path != stable_path {
            *item = Value::String(stable_path.clone());
            changed = true;
        }
    }
    changed
}

fn generated_image_payload(value: &Value) -> Option<(&str, &str)> {
    let record_type = value.get("type").and_then(Value::as_str)?;
    let payload = value.get("payload")?.as_object()?;
    let payload_type = payload.get("type").and_then(Value::as_str)?;
    let completed = payload
        .get("status")
        .and_then(Value::as_str)
        .is_none_or(|status| !matches!(status, "failed" | "cancelled" | "canceled"));
    if !completed {
        return None;
    }
    let image_id = match (record_type, payload_type) {
        ("event_msg", "image_generation_end") => payload.get("call_id"),
        ("response_item", "image_generation_call") => payload.get("id"),
        _ => return None,
    }
    .and_then(Value::as_str)?;
    let encoded = payload.get("result").and_then(Value::as_str)?;
    Some((image_id, encoded))
}

fn safe_generated_image_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn decode_generated_image(encoded: &str) -> Option<(Vec<u8>, &'static str)> {
    let encoded = encoded.trim();
    let payload = if encoded.starts_with("data:image/") {
        let (metadata, payload) = encoded.split_once(',')?;
        if !metadata.ends_with(";base64") {
            return None;
        }
        payload
    } else {
        encoded
    };
    if payload.is_empty() || payload.len() > MAX_GENERATED_IMAGE_BYTES.saturating_mul(2) {
        return None;
    }
    let bytes = general_purpose::STANDARD.decode(payload).ok()?;
    if bytes.len() > MAX_GENERATED_IMAGE_BYTES {
        return None;
    }
    let extension = generated_image_extension(&bytes)?;
    Some((bytes, extension))
}

fn encoded_generated_image_extension(encoded: &str) -> Option<&'static str> {
    let encoded = encoded.trim();
    let payload = if encoded.starts_with("data:image/") {
        let (metadata, payload) = encoded.split_once(',')?;
        if !metadata.ends_with(";base64") {
            return None;
        }
        payload
    } else {
        encoded
    };
    if payload.starts_with("iVBORw0KGgo") {
        Some("png")
    } else if payload.starts_with("/9j/") {
        Some("jpg")
    } else if payload.starts_with("R0lGOD") {
        Some("gif")
    } else if payload.starts_with("UklGR") {
        Some("webp")
    } else {
        None
    }
}

fn generated_image_extension_from_file(path: &Path) -> Option<&'static str> {
    let mut file = fs::File::open(path).ok()?;
    let mut header = [0_u8; 16];
    let read = file.read(&mut header).ok()?;
    generated_image_extension(&header[..read])
}

fn generated_image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

fn now_timestamp() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::{
        archive_staged_thread_row, copy_history_onto_target, create_staged_fork_rollout,
        extract_title, find_task_started_offsets_reverse, fork_history_modes_are_compatible,
        format_copy_validation_failure, normalize_copy_target_directory,
        parse_codex_thread_fork_response, read_session_asset, read_session_record_header,
        read_session_turn_page, read_session_turn_page_desc, read_session_turn_page_with_mode,
        remove_staged_thread_rows, repair_sqlite_db, restore_session_file_if_unchanged,
        same_existing_directory, session_file_fingerprint, sql_quote, SessionReadMode,
        SessionRepairRecord, SessionStore, LOCAL_RECOVERY_CONTEXT_MAX_BYTES,
        LOCAL_RECOVERY_CONTEXT_TRIGGER_BYTES,
    };
    use crate::system_command;
    use serde_json::{json, Value};
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use tempfile::tempdir;

    #[test]
    fn missing_opencodex_repair_covers_empty_archived_and_local_catalog_only() {
        let home = tempdir().unwrap();
        let store = SessionStore::new(home.path().to_path_buf());
        fs::write(home.path().join("config.toml"), "model_provider = 'opencodex'\n[profiles.old]\nmodel_provider = 'opencodex'\n[model_providers.other]\nname = 'Keep me'\n").unwrap();
        let mut files = Vec::new();
        for dir in ["sessions", "archived_sessions"] {
            fs::create_dir(home.path().join(dir)).unwrap();
            let path = home.path().join(dir).join("test.jsonl");
            let metadata =
                json!({"type":"session_meta", "payload":{"id":dir,"model_provider":"opencodex"}});
            let image = json!({"type":"response_item","payload":{"content":[{"type":"input_image","image_url":"data:image/png;base64,KEEP"}]}});
            write_jsonl(&path, &[metadata.clone(), image, metadata]);
            files.push((path.clone(), fs::read(&path).unwrap()));
        }
        let db = home.path().join("state_5.sqlite");
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
            CREATE TABLE threads (id TEXT, model_provider TEXT, first_user_message TEXT);
            INSERT INTO threads VALUES ('empty', 'opencodex', ''), ('other', 'other', 'keep');
            CREATE TABLE local_thread_catalog (host_id TEXT, model_provider TEXT);
            INSERT INTO local_thread_catalog VALUES ('local','opencodex'), ('remote','opencodex');
            CREATE TABLE local_thread_catalog_metadata (id INTEGER, catalog_revision INTEGER);
            INSERT INTO local_thread_catalog_metadata VALUES (1, 0);",
            )
            .unwrap();
        store.repair_missing_opencodex_provider().unwrap();
        let config = fs::read_to_string(home.path().join("config.toml"))
            .unwrap()
            .parse::<toml_edit::Document>()
            .unwrap();
        assert_eq!(config["model_provider"].as_str(), Some("openai"));
        assert_eq!(
            config["profiles"]["old"]["model_provider"].as_str(),
            Some("openai")
        );
        assert_eq!(
            config["model_providers"]["other"]["name"].as_str(),
            Some("Keep me")
        );
        for (path, original) in &files {
            let repaired = fs::read(path).unwrap();
            assert_eq!(original.len(), repaired.len());
            let old: Vec<Value> = String::from_utf8(original.clone())
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let new: Vec<Value> = String::from_utf8(repaired)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(new[1], old[1]);
            assert_eq!(new[0]["payload"]["model_provider"], "openai");
            assert_eq!(new[2]["payload"]["model_provider"], "openai");
        }
        let query = |sql: &str| {
            connection
                .query_row(sql, [], |row| row.get::<_, String>(0))
                .unwrap()
        };
        assert_eq!(
            query("SELECT model_provider FROM threads WHERE id = 'empty'"),
            "openai"
        );
        assert_eq!(
            query("SELECT model_provider FROM threads WHERE id = 'other'"),
            "other"
        );
        assert_eq!(
            query("SELECT model_provider FROM local_thread_catalog WHERE host_id = 'remote'"),
            "opencodex"
        );
        assert_eq!(
            query("SELECT model_provider FROM local_thread_catalog WHERE host_id = 'local'"),
            "openai"
        );
        let backup = fs::read_dir(home.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("state_5.sqlite.opencodex-repair-")
            })
            .unwrap();
        let backup_db = rusqlite::Connection::open(backup).unwrap();
        assert_eq!(
            backup_db
                .query_row(
                    "SELECT model_provider FROM threads WHERE id = 'empty'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "opencodex"
        );
        store.repair_missing_opencodex_provider().unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT catalog_revision FROM local_thread_catalog_metadata",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
    }

    #[test]
    fn missing_opencodex_repair_preserves_defined_provider_and_other_instance() {
        let home = tempdir().unwrap();
        fs::write(home.path().join("config.toml"), "model_provider = 'opencodex'\n[model_providers.opencodex]\nbase_url = 'http://127.0.0.1:15800/v1'\n").unwrap();
        fs::create_dir(home.path().join("sessions")).unwrap();
        let path = home.path().join("sessions/test.jsonl");
        write_jsonl(
            &path,
            &[json!({"type":"session_meta","payload":{"model_provider":"opencodex"}})],
        );
        let original = fs::read(&path).unwrap();
        SessionStore::new(home.path().to_path_buf())
            .repair_missing_opencodex_provider()
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        #[cfg(unix)]
        {
            let other = tempdir().unwrap();
            fs::create_dir(other.path().join("sessions")).unwrap();
            std::os::unix::fs::symlink(
                home.path().join("sessions"),
                other.path().join("sessions/foreign"),
            )
            .unwrap();
            SessionStore::new(other.path().to_path_buf())
                .repair_missing_opencodex_provider()
                .unwrap();
            assert_eq!(fs::read(&path).unwrap(), original);
        }
    }

    #[cfg(unix)]
    #[test]
    fn missing_opencodex_repair_rejects_foreign_database_links() {
        let home = tempdir().unwrap();
        let other = tempdir().unwrap();
        let db = other.path().join("state_5.sqlite");
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection.execute_batch("CREATE TABLE threads(model_provider TEXT); INSERT INTO threads VALUES('opencodex');").unwrap();
        std::os::unix::fs::symlink(&db, home.path().join("state_5.sqlite")).unwrap();
        let error = SessionStore::new(home.path().to_path_buf())
            .repair_missing_opencodex_provider()
            .unwrap_err();
        assert!(error.contains("实例目录之外"));
        assert_eq!(
            connection
                .query_row("SELECT model_provider FROM threads", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "opencodex"
        );
    }

    fn write_jsonl(path: &Path, items: &[Value]) {
        let mut content = items
            .iter()
            .map(|item| serde_json::to_string(item).expect("serialize jsonl item"))
            .collect::<Vec<_>>()
            .join("\n");
        content.push('\n');
        fs::write(path, content).expect("write jsonl");
    }

    #[test]
    fn copy_target_directory_requires_an_existing_absolute_folder() {
        let target = tempdir().expect("target directory");
        assert_eq!(
            normalize_copy_target_directory(&target.path().to_string_lossy())
                .expect("valid target"),
            target.path().to_string_lossy()
        );
        assert!(normalize_copy_target_directory("relative/project")
            .expect_err("relative target should fail")
            .contains("绝对路径"));
        assert!(
            normalize_copy_target_directory(&target.path().join("missing").to_string_lossy())
                .expect_err("missing target should fail")
                .contains("不存在")
        );
    }

    #[test]
    fn copy_target_directory_must_differ_from_the_source_directory() {
        let source = tempdir().expect("source directory");
        let target = tempdir().expect("target directory");
        assert!(same_existing_directory(
            &source.path().to_string_lossy(),
            &source.path().join(".").to_string_lossy()
        ));
        assert!(!same_existing_directory(
            &source.path().to_string_lossy(),
            &target.path().to_string_lossy()
        ));
    }

    #[test]
    fn parses_the_official_codex_thread_fork_response() {
        let response = json!({
            "id": 2,
            "result": {
                "thread": {
                    "id": "01a03a00-0000-7000-8000-000000000001",
                    "historyMode": "paginated",
                    "cwd": "/tmp/target"
                }
            }
        });
        let result = parse_codex_thread_fork_response(&response).expect("fork response");
        assert_eq!(result.session_id, "01a03a00-0000-7000-8000-000000000001");
        assert_eq!(result.history_mode, "paginated");
        assert_eq!(result.project_path, "/tmp/target");
        assert!(
            parse_codex_thread_fork_response(&json!({ "id": 2, "result": {} }))
                .expect_err("missing id should fail")
                .contains("新会话 ID")
        );
    }

    #[test]
    fn imported_legacy_history_accepts_a_legacy_fork_but_paginated_history_does_not() {
        assert!(fork_history_modes_are_compatible("legacy", "legacy"));
        assert!(fork_history_modes_are_compatible("legacy", "paginated"));
        assert!(fork_history_modes_are_compatible("paginated", "paginated"));
        assert!(!fork_history_modes_are_compatible("paginated", "legacy"));
        assert!(!fork_history_modes_are_compatible("legacy", "unknown"));
    }

    #[test]
    fn failed_fork_validation_reports_whether_the_new_copy_was_rolled_back() {
        assert_eq!(
            format_copy_validation_failure("模式错误", true, None, None),
            "模式错误，本次新建副本已回滚"
        );
        let incomplete = format_copy_validation_failure(
            "模式错误",
            true,
            Some("文件仍被占用"),
            Some("临时索引仍被占用"),
        );
        assert!(incomplete.contains("回滚新建副本失败: 文件仍被占用"));
        assert!(incomplete.contains("清理临时复制数据失败: 临时索引仍被占用"));
        assert!(!incomplete.contains("已回滚"));
        assert_eq!(
            format_copy_validation_failure("ID 重复", false, None, None),
            "ID 重复"
        );
    }

    #[test]
    fn failed_fork_validation_removes_the_new_file_and_index_rows() {
        let codex = tempdir().expect("codex home");
        let sessions_dir = codex.path().join("sessions/2026/08/26");
        fs::create_dir_all(&sessions_dir).expect("sessions directory");
        let session_id = "01a03be2-4a51-7df1-82a0-396038f1b0c8";
        let session_path = sessions_dir.join(format!("rollout-{session_id}.jsonl"));
        fs::write(
            &session_path,
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":session_id}})
            ),
        )
        .expect("fork rollout");
        let state_db = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &state_db,
            &format!(
                "CREATE TABLE threads (id TEXT PRIMARY KEY);\
                 CREATE TABLE local_thread_catalog (thread_id TEXT PRIMARY KEY);\
                 INSERT INTO threads VALUES ('{session_id}');\
                 INSERT INTO local_thread_catalog VALUES ('{session_id}');"
            ),
        );
        let history_db = codex.path().join("thread_history_1.sqlite");
        run_sqlite_test(
            &history_db,
            &format!(
                "CREATE TABLE thread_items (thread_id TEXT, item_id TEXT);\
                 CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT);\
                 CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY);\
                 INSERT INTO thread_items VALUES ('{session_id}', 'item');\
                 INSERT INTO thread_turns VALUES ('{session_id}', 'turn');\
                 INSERT INTO thread_history_projection_state VALUES ('{session_id}');"
            ),
        );

        let store = SessionStore::new(codex.path().to_path_buf());
        store
            .cleanup_created_fork(session_id, &HashSet::new())
            .expect("rollback invalid fork");

        assert!(!session_path.exists());
        assert_eq!(
            run_sqlite_test_output(
                &state_db,
                &format!("SELECT COUNT(*) FROM threads WHERE id = '{session_id}';")
            )
            .trim(),
            "0"
        );
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                &format!(
                    "SELECT COUNT(*) FROM thread_history_projection_state WHERE thread_id = '{session_id}';"
                )
            )
            .trim(),
            "0"
        );
    }

    #[test]
    fn failed_fork_validation_never_removes_a_preexisting_session() {
        let codex = tempdir().expect("codex home");
        let sessions_dir = codex.path().join("sessions/2026/08/26");
        fs::create_dir_all(&sessions_dir).expect("sessions directory");
        let session_id = "01a03be2-4a51-7df1-82a0-396038f1b0c8";
        let session_path = sessions_dir.join(format!("rollout-{session_id}.jsonl"));
        fs::write(
            &session_path,
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":session_id}})
            ),
        )
        .expect("preexisting rollout");
        let state_db = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &state_db,
            &format!(
                "CREATE TABLE threads (id TEXT PRIMARY KEY);\
                 INSERT INTO threads VALUES ('{session_id}');"
            ),
        );

        let store = SessionStore::new(codex.path().to_path_buf());
        let error = store
            .cleanup_created_fork(session_id, &HashSet::from([session_path.clone()]))
            .expect_err("preexisting session must not be rolled back");

        assert!(error.contains("复制前已存在"));
        assert!(session_path.exists());
        assert_eq!(
            run_sqlite_test_output(
                &state_db,
                &format!("SELECT COUNT(*) FROM threads WHERE id = '{session_id}';")
            )
            .trim(),
            "1"
        );
    }

    #[test]
    fn stages_a_fork_with_a_fresh_identity_and_contiguous_ordinals() {
        let source_dir = tempdir().expect("source directory");
        let target_dir = tempdir().expect("target directory");
        let source_path = source_dir.path().join("source.jsonl");
        let staged_path = target_dir.path().join("staged.jsonl");
        fs::write(
            &source_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"source","session_id":"source","thread_id":"source","cwd":"/old","model_provider":"old"},"ordinal":0}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"保留历史"}]},"ordinal":476}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"reasoning","id":"rs_source-account","encrypted_content":"source-ciphertext"},"ordinal":477}"#,
                "\n",
                r#"{"type":"compacted","payload":{"message":"保留摘要","replacement_history":[{"type":"message","id":"visible-summary","role":"user","content":[{"type":"input_text","text":"可读摘要"}]},{"type":"compaction","id":"cmp_source-account","encrypted_content":"source-ciphertext"}]},"ordinal":478}"#,
                "\n",
                "not-json\n",
                r#"{"type":"event_msg","payload":{"type":"task_complete"},"ordinal":627}"#,
                "\n"
            ),
        )
        .expect("write source");
        let created_at = chrono::DateTime::parse_from_rfc3339("2026-08-25T12:00:00Z")
            .expect("timestamp")
            .with_timezone(&chrono::Utc);

        create_staged_fork_rollout(
            source_dir.path(),
            &source_path,
            &staged_path,
            "staged-id",
            &target_dir.path().to_string_lossy(),
            "target-provider",
            created_at,
        )
        .expect("stage rollout");

        let values = fs::read_to_string(staged_path)
            .expect("read staged")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("valid staged line"))
            .collect::<Vec<_>>();
        assert_eq!(values.len(), 4);
        assert_eq!(
            values
                .iter()
                .map(|value| value["ordinal"].as_u64().expect("ordinal"))
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3]
        );
        assert_eq!(values[0]["payload"]["id"], "staged-id");
        assert_eq!(values[0]["payload"]["session_id"], "staged-id");
        assert_eq!(values[0]["payload"]["thread_id"], "staged-id");
        assert_eq!(values[0]["payload"]["model_provider"], "target-provider");
        assert_eq!(
            values[0]["payload"]["cwd"],
            target_dir.path().to_string_lossy().as_ref()
        );
        assert_eq!(values[1]["payload"]["type"], "message");
        assert_eq!(values[2]["type"], "compacted");
        assert_eq!(
            values[2]["payload"]["replacement_history"]
                .as_array()
                .expect("replacement history")
                .len(),
            1
        );
        assert_eq!(
            values[2]["payload"]["replacement_history"][0]["id"],
            "visible-summary"
        );
        assert_eq!(values[3]["payload"]["type"], "task_complete");
        let staged = values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!staged.contains("rs_source-account"));
        assert!(!staged.contains("cmp_source-account"));
        assert!(!staged.contains("source-ciphertext"));
    }

    #[test]
    fn stages_an_oversized_fork_with_a_portable_local_compaction() {
        let source_dir = tempdir().expect("source directory");
        let target_dir = tempdir().expect("target directory");
        let source_path = source_dir.path().join("source.jsonl");
        let staged_path = target_dir.path().join("staged.jsonl");
        write_jsonl(
            &source_path,
            &[
                json!({
                    "type": "session_meta",
                    "payload": {"id": "source", "model_provider": "openai"},
                    "ordinal": 0
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "保留最近问题"}]
                    },
                    "ordinal": 1
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "custom_tool_call_output",
                        "call_id": "large-tool-output",
                        "output": "x".repeat(LOCAL_RECOVERY_CONTEXT_TRIGGER_BYTES + 1024)
                    },
                    "ordinal": 2
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": "保留最近回答"}]
                    },
                    "ordinal": 3
                }),
            ],
        );

        create_staged_fork_rollout(
            source_dir.path(),
            &source_path,
            &staged_path,
            "staged-id",
            &target_dir.path().to_string_lossy(),
            "openai",
            chrono::Utc::now(),
        )
        .expect("stage oversized rollout");

        let staged = fs::read_to_string(staged_path).expect("read staged rollout");
        let values = staged
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("valid staged line"))
            .collect::<Vec<_>>();
        let compacted = values.last().expect("local recovery compaction");
        assert_eq!(compacted["type"], "compacted");
        assert_eq!(compacted["ordinal"], 4);
        assert_eq!(
            compacted["payload"]["replacement_history"]
                .as_array()
                .expect("replacement history")
                .len(),
            1
        );
        let portable_context = compacted["payload"].to_string();
        assert!(portable_context.contains("保留最近问题"));
        assert!(portable_context.contains("保留最近回答"));
        assert!(!portable_context.contains("large-tool-output"));
        assert!(
            portable_context.len() <= LOCAL_RECOVERY_CONTEXT_MAX_BYTES,
            "portable context must remain bounded"
        );
    }

    #[test]
    fn stages_the_complete_lineage_of_an_existing_paginated_fork() {
        let source_home = tempdir().expect("source home");
        let target_dir = tempdir().expect("target directory");
        let sessions_dir = source_home.path().join("sessions/2026/08/25");
        fs::create_dir_all(&sessions_dir).expect("sessions directory");
        let parent_path = sessions_dir.join("rollout-2026-08-25T10-00-00-parent-id.jsonl");
        let parent_meta = concat!(
            r#"{"type":"session_meta","payload":{"id":"parent-id"},"ordinal":0}"#,
            "\n"
        );
        let inherited = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"继承内容"}]},"ordinal":1}"#,
            "\n"
        );
        let excluded = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"截断后内容"}]},"ordinal":2}"#,
            "\n"
        );
        fs::write(&parent_path, format!("{parent_meta}{inherited}{excluded}"))
            .expect("write parent");
        let cutoff = (parent_meta.len() + inherited.len()) as u64;
        let child_path = sessions_dir.join("rollout-2026-08-25T11-00-00-child-id.jsonl");
        fs::write(
            &child_path,
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "child-id",
                        "history_base": {
                            "thread_id": "parent-id",
                            "end_ordinal_exclusive": 2,
                            "end_byte_offset": cutoff
                        }
                    },
                    "ordinal": 2
                }),
                serde_json::json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"text": "子会话内容"}]
                    },
                    "ordinal": 3
                })
            ),
        )
        .expect("write child");
        let staged_path = target_dir.path().join("staged.jsonl");

        create_staged_fork_rollout(
            source_home.path(),
            &child_path,
            &staged_path,
            "staged-id",
            &target_dir.path().to_string_lossy(),
            "openai",
            chrono::Utc::now(),
        )
        .expect("stage fork lineage");

        let staged = fs::read_to_string(staged_path).expect("read staged");
        assert!(staged.contains("继承内容"));
        assert!(!staged.contains("截断后内容"));
        assert!(staged.contains("子会话内容"));
        assert!(!staged.contains("history_base"));
        assert_eq!(
            staged
                .lines()
                .map(|line| {
                    serde_json::from_str::<Value>(line).expect("valid staged line")["ordinal"]
                        .as_u64()
                        .expect("ordinal")
                })
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn stages_paginated_segments_that_share_one_logical_session_id() {
        const LOGICAL: &str = "01a088de-9a36-71c0-ab5f-b60a28439539";
        const SEGMENT: &str = "01a09f84-79d9-7c63-8988-ce010baed7ca";
        let source_home = tempdir().expect("source home");
        let target_dir = tempdir().expect("target directory");
        let sessions_dir = source_home.path().join("sessions/2026/09/14");
        fs::create_dir_all(&sessions_dir).expect("sessions directory");

        let first_path = sessions_dir.join(format!("rollout-2026-09-10T09-11-25-{LOGICAL}.jsonl"));
        let first_meta = format!(
            "{}\n",
            serde_json::json!({
                "type": "session_meta",
                "payload": {"id": LOGICAL},
                "ordinal": 0
            })
        );
        let first_message = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"第一段内容"}]},"ordinal":1}"#,
            "\n"
        );
        fs::write(&first_path, format!("{first_meta}{first_message}"))
            .expect("write first segment");
        let cutoff = (first_meta.len() + first_message.len()) as u64;

        let second_path = sessions_dir.join(format!(
            "rollout-2026-09-14T18-44-14-{LOGICAL}_{SEGMENT}.jsonl"
        ));
        fs::write(
            &second_path,
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "type": "session_meta",
                    "payload": {
                        "id": LOGICAL,
                        "history_base": {
                            "thread_id": LOGICAL,
                            "end_ordinal_exclusive": 2,
                            "end_byte_offset": cutoff
                        }
                    },
                    "ordinal": 2
                }),
                serde_json::json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"text": "第二段内容"}]
                    },
                    "ordinal": 3
                })
            ),
        )
        .expect("write second segment");
        let staged_path = target_dir.path().join("staged.jsonl");

        create_staged_fork_rollout(
            source_home.path(),
            &second_path,
            &staged_path,
            "staged-id",
            &target_dir.path().to_string_lossy(),
            "openai",
            chrono::Utc::now(),
        )
        .expect("stage split lineage");

        let staged = fs::read_to_string(staged_path).expect("read staged");
        assert!(staged.contains("第一段内容"));
        assert!(staged.contains("第二段内容"));
        assert!(!staged.contains("history_base"));
        assert_eq!(
            staged
                .lines()
                .map(|line| {
                    serde_json::from_str::<Value>(line).expect("valid staged line")["ordinal"]
                        .as_u64()
                        .expect("ordinal")
                })
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn copies_a_paginated_session_without_calling_unsupported_native_fork() {
        const ANCESTOR_ID: &str = "b9c369f0-d9af-43f6-bfc0-469a7564e7c3";
        const SOURCE_ID: &str = "01a088de-9a36-71c0-ab5f-b60a28439539";
        const SEGMENT_ID: &str = "01a09f84-79d9-7c63-8988-ce010baed7ca";
        let source_home = tempdir().expect("source home");
        let target_home = tempdir().expect("target home");
        let source_project = tempdir().expect("source project");
        let target_project = tempdir().expect("target project");
        let source_sessions = source_home.path().join("sessions/2026/09/17");
        fs::create_dir_all(&source_sessions).expect("source sessions directory");
        let archived_sessions = source_home.path().join("archived_sessions");
        fs::create_dir_all(&archived_sessions).expect("archived sessions directory");
        let ancestor_path =
            archived_sessions.join(format!("rollout-2026-09-16T09-00-00-{ANCESTOR_ID}.jsonl"));
        let ancestor_content = format!(
            "{}\n{}\n",
            json!({
                "type": "session_meta",
                "payload": {
                    "id": ANCESTOR_ID,
                    "cwd": source_project.path(),
                    "history_mode": "paginated"
                },
                "ordinal": 0
            }),
            json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"text": "祖先会话内容"}]
                },
                "ordinal": 1
            })
        );
        fs::write(&ancestor_path, &ancestor_content).expect("write ancestor segment");
        let first_path =
            source_sessions.join(format!("rollout-2026-09-17T10-00-00-{SOURCE_ID}.jsonl"));
        let first_content = format!(
            "{}\n{}\n",
            json!({
                "type": "session_meta",
                "payload": {
                    "id": SOURCE_ID,
                    "session_id": SOURCE_ID,
                    "cwd": source_project.path(),
                    "model_provider": "openai",
                    "history_mode": "paginated",
                    "history_base": {
                        "thread_id": ANCESTOR_ID,
                        "end_ordinal_exclusive": 2,
                        "end_byte_offset": ancestor_content.len()
                    }
                },
                "ordinal": 2
            }),
            json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"text": "需要跨目录复制的分页会话"}]
                },
                "ordinal": 3
            })
        );
        fs::write(&first_path, &first_content).expect("write first source segment");
        let source_path = source_sessions.join(format!(
            "rollout-2026-09-17T11-00-00-{SOURCE_ID}_{SEGMENT_ID}.jsonl"
        ));
        fs::write(
            &source_path,
            format!(
                "{}\n{}\n",
                json!({
                    "type": "session_meta",
                    "payload": {
                        "id": SOURCE_ID,
                        "session_id": SOURCE_ID,
                        "cwd": source_project.path(),
                        "model_provider": "openai",
                        "history_mode": "paginated",
                        "history_base": {
                            "thread_id": SOURCE_ID,
                            "end_ordinal_exclusive": 4,
                            "end_byte_offset": first_content.len()
                        }
                    },
                    "ordinal": 4
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"text": "分页续写内容也必须保留"}]
                    },
                    "ordinal": 5
                })
            ),
        )
        .expect("write second source segment");
        let history_schema = r#"
            CREATE TABLE thread_items (
                thread_id TEXT NOT NULL,
                turn_id TEXT NOT NULL,
                item_id TEXT NOT NULL,
                rollout_ordinal INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL,
                item_json TEXT NOT NULL,
                item_type TEXT NOT NULL DEFAULT '',
                updated_at_ordinal INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (thread_id, turn_id, item_id)
            );
            CREATE UNIQUE INDEX idx_thread_items_page
                ON thread_items(thread_id, rollout_ordinal);
            CREATE TABLE thread_turns (
                thread_id TEXT NOT NULL,
                turn_id TEXT NOT NULL,
                rollout_ordinal INTEGER NOT NULL,
                status TEXT NOT NULL,
                error_json TEXT,
                started_at INTEGER,
                completed_at INTEGER,
                duration_ms INTEGER,
                first_user_item_id TEXT,
                final_agent_item_id TEXT,
                rollout_byte_offset INTEGER,
                rollout_end_ordinal INTEGER,
                rollout_end_byte_offset INTEGER,
                PRIMARY KEY (thread_id, turn_id)
            );
            CREATE UNIQUE INDEX idx_thread_turns_page
                ON thread_turns(thread_id, rollout_ordinal);
            CREATE TABLE thread_history_projection_state (
                thread_id TEXT PRIMARY KEY,
                next_rollout_byte_offset INTEGER NOT NULL,
                next_rollout_ordinal INTEGER NOT NULL
            );
        "#;
        let source_history_db = source_home.path().join("thread_history_1.sqlite");
        run_sqlite_test(&source_history_db, history_schema);
        run_sqlite_test(
            &source_history_db,
            &format!(
                r#"
                    INSERT INTO thread_items VALUES
                        ('{ANCESTOR_ID}', 'turn-0', 'ancestor-1', 1, 500,
                         '{{"type":"userMessage","id":"ancestor-1","content":[]}}',
                         'userMessage', 1),
                        ('{SOURCE_ID}', 'turn-1', 'user-1', 3, 1000,
                         '{{"type":"userMessage","id":"user-1","content":[]}}',
                         'userMessage', 3),
                        ('{SEGMENT_ID}', 'turn-2', 'agent-1', 5, 2000,
                         '{{"type":"agentMessage","id":"agent-1","text":"续写"}}',
                         'agentMessage', 5);
                    INSERT INTO thread_turns VALUES
                        ('{ANCESTOR_ID}', 'turn-0', 1, 'completed', NULL, 0, 1, 500,
                         'ancestor-1', NULL, 0, 1, 1),
                        ('{SOURCE_ID}', 'turn-1', 3, 'completed', NULL, 1, 2, 1000,
                         'user-1', NULL, 0, 3, 1),
                        ('{SEGMENT_ID}', 'turn-2', 5, 'completed', NULL, 3, 4, 1000,
                         NULL, 'agent-1', 0, 5, 1);
                "#,
            ),
        );
        fs::write(
            target_home.path().join("config.toml"),
            "model_provider = \"openai\"\n",
        )
        .expect("write target config");
        let state_db = target_home.path().join("state_5.sqlite");
        run_sqlite_test(
            &state_db,
            r#"
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    title TEXT,
                    cwd TEXT,
                    model_provider TEXT,
                    history_mode TEXT,
                    rollout_path TEXT
                );
            "#,
        );
        let target_history_db = target_home.path().join("thread_history_1.sqlite");
        run_sqlite_test(&target_history_db, history_schema);

        let result = SessionStore::new(source_home.path().to_path_buf())
            .copy_session_to_store(
                &SessionStore::new(target_home.path().to_path_buf()),
                SOURCE_ID,
                "副本",
                &target_project.path().to_string_lossy(),
            )
            .expect("copy paginated session directly");

        assert_ne!(result.session_id, SOURCE_ID);
        assert!(result.title.ends_with("副本"));
        assert_eq!(
            result.project_path.as_deref(),
            Some(target_project.path().to_string_lossy().as_ref())
        );
        let copied_path = super::collect_jsonl_files(&target_home.path().join("sessions"))
            .expect("list copied rollouts")
            .into_iter()
            .find(|path| {
                super::read_session_meta_value(path)
                    .ok()
                    .and_then(|meta| {
                        meta.pointer("/payload/id")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .as_deref()
                    == Some(result.session_id.as_str())
            })
            .expect("copied rollout");
        let copied = fs::read_to_string(&copied_path).expect("read copied rollout");
        assert!(copied.contains("祖先会话内容"));
        assert!(copied.contains("需要跨目录复制的分页会话"));
        assert!(copied.contains("分页续写内容也必须保留"));
        assert!(!copied.contains("history_base"));
        assert_eq!(
            run_sqlite_test_output(
                &state_db,
                &format!(
                    "SELECT cwd || '|' || history_mode FROM threads WHERE id = '{}';",
                    result.session_id
                )
            )
            .trim(),
            format!("{}|paginated", target_project.path().to_string_lossy())
        );
        assert_eq!(
            run_sqlite_test_output(
                &target_history_db,
                &format!(
                    "SELECT (SELECT COUNT(*) FROM thread_items WHERE thread_id = '{0}') || '|' || \
                     (SELECT COUNT(*) FROM thread_turns WHERE thread_id = '{0}') || '|' || \
                     (SELECT COUNT(*) FROM thread_history_projection_state WHERE thread_id = '{0}');",
                    result.session_id
                )
            )
            .trim(),
            "3|3|1"
        );
        assert_eq!(
            run_sqlite_test_output(
                &target_history_db,
                &format!(
                    "SELECT next_rollout_byte_offset || '|' || next_rollout_ordinal \
                     FROM thread_history_projection_state WHERE thread_id = '{}';",
                    result.session_id
                )
            )
            .trim(),
            format!("{}|4", fs::metadata(copied_path).unwrap().len())
        );
    }

    #[test]
    fn removes_only_the_staged_thread_rows() {
        let temp = tempdir().expect("temp directory");
        let db_path = temp.path().join("state_5.sqlite");
        run_sqlite_test(
            &db_path,
            r#"
                CREATE TABLE threads (id TEXT PRIMARY KEY);
                CREATE TABLE thread_items (thread_id TEXT NOT NULL, item_id TEXT NOT NULL);
                CREATE TABLE thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL);
                CREATE TABLE thread_history_projection_state (
                    thread_id TEXT PRIMARY KEY,
                    next_rollout_byte_offset INTEGER NOT NULL,
                    next_rollout_ordinal INTEGER NOT NULL
                );
                INSERT INTO threads (id) VALUES ('staged'), ('keep');
                INSERT INTO thread_items (thread_id, item_id) VALUES ('staged', 'drop'), ('keep', 'keep');
                INSERT INTO thread_turns (thread_id, turn_id) VALUES ('staged', 'drop'), ('keep', 'keep');
                INSERT INTO thread_history_projection_state VALUES ('staged', 1, 1), ('keep', 1, 1);
            "#,
        );

        remove_staged_thread_rows(&db_path, "staged").expect("remove staged rows");

        for table in [
            "threads",
            "thread_items",
            "thread_turns",
            "thread_history_projection_state",
        ] {
            assert_eq!(
                run_sqlite_test_output(
                    &db_path,
                    &format!(
                        "SELECT COUNT(*) FROM {table} WHERE {} = 'staged';",
                        if table == "threads" {
                            "id"
                        } else {
                            "thread_id"
                        }
                    ),
                )
                .trim(),
                "0"
            );
            assert_eq!(
                run_sqlite_test_output(
                    &db_path,
                    &format!(
                        "SELECT COUNT(*) FROM {table} WHERE {} = 'keep';",
                        if table == "threads" {
                            "id"
                        } else {
                            "thread_id"
                        }
                    ),
                )
                .trim(),
                "1"
            );
        }
    }

    #[test]
    fn archives_a_staged_fork_base_without_removing_its_history_projection() {
        let temp = tempdir().expect("temp directory");
        let db_path = temp.path().join("state_5.sqlite");
        let archived_path = temp.path().join("archived_sessions/staged.jsonl");
        run_sqlite_test(
            &db_path,
            r#"
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    rollout_path TEXT,
                    archived INTEGER NOT NULL DEFAULT 0,
                    archived_at INTEGER
                );
                CREATE TABLE thread_items (thread_id TEXT NOT NULL, item_id TEXT NOT NULL);
                CREATE TABLE local_thread_catalog (host_id TEXT NOT NULL, thread_id TEXT NOT NULL);
                INSERT INTO threads (id, rollout_path) VALUES ('staged', '/old/staged.jsonl');
                INSERT INTO thread_items (thread_id, item_id) VALUES ('staged', 'history');
                INSERT INTO local_thread_catalog (host_id, thread_id) VALUES ('local', 'staged');
            "#,
        );

        archive_staged_thread_row(&db_path, "staged", &archived_path).expect("archive staged row");

        let row = run_sqlite_test_output(
            &db_path,
            "SELECT rollout_path || '|' || archived || '|' || (archived_at IS NOT NULL) FROM threads WHERE id = 'staged';",
        );
        assert_eq!(
            row.trim(),
            format!("{}|1|1", archived_path.to_string_lossy())
        );
        assert_eq!(
            run_sqlite_test_output(
                &db_path,
                "SELECT COUNT(*) FROM thread_items WHERE thread_id = 'staged';",
            )
            .trim(),
            "1"
        );
        assert_eq!(
            run_sqlite_test_output(
                &db_path,
                "SELECT COUNT(*) FROM local_thread_catalog WHERE thread_id = 'staged';",
            )
            .trim(),
            "0"
        );
    }

    #[test]
    fn sqlite_visibility_repair_preserves_and_recovers_paginated_history_mode() {
        let codex = tempdir().expect("codex tempdir");
        let existing_path = codex.path().join("existing-paginated.jsonl");
        let missing_path = codex.path().join("missing-paginated.jsonl");
        let legacy_path = codex.path().join("legacy.jsonl");
        for path in [&existing_path, &missing_path] {
            fs::write(
                path,
                concat!(
                    r#"{"type":"session_meta","payload":{"id":"paginated"},"ordinal":0}"#,
                    "\n",
                    r#"{"type":"response_item","payload":{"type":"message"},"ordinal":1}"#,
                    "\n"
                ),
            )
            .expect("write paginated rollout");
        }
        fs::write(
            &legacy_path,
            concat!(r#"{"type":"session_meta","payload":{"id":"legacy"}}"#, "\n"),
        )
        .expect("write legacy rollout");
        let db_path = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &db_path,
            r#"
                CREATE TABLE threads (id TEXT PRIMARY KEY, history_mode TEXT);
                INSERT INTO threads (id, history_mode) VALUES ('existing', 'legacy');
            "#,
        );
        let records = vec![
            SessionRepairRecord {
                id: "existing".to_string(),
                title: "Existing".to_string(),
                path: existing_path,
                updated_at: 10,
            },
            SessionRepairRecord {
                id: "missing".to_string(),
                title: "Missing".to_string(),
                path: missing_path,
                updated_at: 10,
            },
            SessionRepairRecord {
                id: "legacy".to_string(),
                title: "Legacy".to_string(),
                path: legacy_path,
                updated_at: 10,
            },
        ];

        assert_eq!(
            repair_sqlite_db(&db_path, "openai", Some(&records), None).expect("repair sqlite"),
            3
        );
        let rows = run_sqlite_test_output(
            &db_path,
            "SELECT id || '|' || history_mode FROM threads ORDER BY id;",
        );
        assert_eq!(
            rows.lines().collect::<Vec<_>>(),
            vec!["existing|paginated", "legacy|legacy", "missing|paginated"]
        );
    }

    fn task_started(turn_id: &str, timestamp: &str) -> Value {
        json!({
            "timestamp": timestamp,
            "type": "event_msg",
            "payload": { "type": "task_started", "turn_id": turn_id }
        })
    }

    fn task_complete(turn_id: &str, timestamp: &str) -> Value {
        json!({
            "timestamp": timestamp,
            "type": "event_msg",
            "payload": { "type": "task_complete", "turn_id": turn_id }
        })
    }

    fn response_message(id: &str, role: &str, timestamp: &str, content: Vec<Value>) -> Value {
        json!({
            "timestamp": timestamp,
            "type": "response_item",
            "payload": {
                "type": "message",
                "id": id,
                "role": role,
                "content": content
            }
        })
    }

    #[test]
    fn duplicate_session_ids_use_the_largest_rollout_for_listing_and_content() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions/2026/08/26");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let fragment_path = sessions_dir.join("fragment.jsonl");
        let canonical_path = sessions_dir.join("canonical.jsonl");
        write_jsonl(
            &fragment_path,
            &[
                json!({
                    "type":"session_meta",
                    "payload":{"id":"duplicate-session","cwd":"/tmp/project"}
                }),
                task_started("fragment-turn", "2026-08-10T01:00:00Z"),
                response_message(
                    "fragment-message",
                    "user",
                    "2026-08-10T01:00:01Z",
                    vec![json!({"type":"input_text","text":"残缺会话"})],
                ),
            ],
        );
        write_jsonl(
            &canonical_path,
            &[
                json!({
                    "type":"session_meta",
                    "payload":{"id":"duplicate-session","cwd":"/tmp/project"}
                }),
                task_started("turn-one", "2026-08-10T01:00:00Z"),
                response_message(
                    "message-one",
                    "user",
                    "2026-08-10T01:00:01Z",
                    vec![json!({"type":"input_text","text":"完整会话第一轮"})],
                ),
                task_complete("turn-one", "2026-08-10T01:00:02Z"),
                task_started("turn-two", "2026-08-10T02:00:00Z"),
                response_message(
                    "message-two",
                    "user",
                    "2026-08-10T02:00:01Z",
                    vec![json!({"type":"input_text","text":"完整会话第二轮"})],
                ),
                task_complete("turn-two", "2026-08-10T02:00:02Z"),
            ],
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let sessions = store
            .list_sessions(None, None)
            .expect("list canonical sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "duplicate-session");
        assert_eq!(sessions[0].path, canonical_path.to_string_lossy());

        let content = store
            .list_session_content("duplicate-session", None, Some(20), Some("asc"))
            .expect("read canonical session content");
        assert_eq!(content.turns.len(), 2);
        assert_eq!(content.turns[0].id, "turn-one");
        assert_eq!(content.turns[1].id, "turn-two");
    }

    #[test]
    fn pages_session_turns_and_loads_inline_images_on_demand() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-content.jsonl");
        let local_image = codex.path().join("preview.png");
        fs::write(&local_image, b"image").expect("write local image");
        write_jsonl(
            &session_path,
            &[
                json!({"type":"session_meta","payload":{"id":"session-content"}}),
                task_started("turn-one", "2026-08-10T01:00:00Z"),
                response_message(
                    "message-one",
                    "user",
                    "2026-08-10T01:00:01Z",
                    vec![
                        json!({"type":"input_text","text":"第一轮问题"}),
                        json!({"type":"input_image","image_url":"data:image/png;base64,aGVsbG8="}),
                    ],
                ),
                json!({
                    "timestamp":"2026-08-10T01:00:01Z",
                    "type":"event_msg",
                    "payload":{
                        "type":"user_message",
                        "message":"第一轮问题",
                        "local_images":[local_image.to_string_lossy()]
                    }
                }),
                response_message(
                    "message-two",
                    "assistant",
                    "2026-08-10T01:00:02Z",
                    vec![json!({"type":"output_text","text":"第一轮回答"})],
                ),
                task_complete("turn-one", "2026-08-10T01:00:03Z"),
                task_started("turn-two", "2026-08-10T02:00:00Z"),
                response_message(
                    "message-three",
                    "user",
                    "2026-08-10T02:00:01Z",
                    vec![json!({"type":"input_text","text":"第二轮问题"})],
                ),
                task_complete("turn-two", "2026-08-10T02:00:02Z"),
            ],
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let first_page = store
            .list_session_content("session-content", None, Some(1), None)
            .expect("first page");
        assert_eq!(first_page.turns.len(), 1);
        assert_eq!(first_page.turns[0].id, "turn-one");
        assert_eq!(first_page.turns[0].messages.len(), 2);
        let image = &first_page.turns[0].messages[0].attachments[0];
        assert_eq!(image.kind, "image");
        assert!(image.inline);
        assert_eq!(
            image.source_path.as_deref(),
            Some(local_image.to_string_lossy().as_ref())
        );
        let asset = store
            .get_session_asset("session-content", &image.id)
            .expect("load image");
        assert_eq!(asset.mime_type, "image/png");
        assert_eq!(asset.data_url, "data:image/png;base64,aGVsbG8=");

        let second_page = store
            .list_session_content("session-content", first_page.next_cursor, Some(1), None)
            .expect("second page");
        assert_eq!(second_page.turns.len(), 1);
        assert_eq!(second_page.turns[0].id, "turn-two");
        assert!(second_page.next_cursor.is_none());
    }

    #[test]
    fn pages_session_turns_in_descending_order_without_returning_every_turn() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-desc-content.jsonl");
        let mut lines = vec![json!({
            "type":"session_meta",
            "payload":{"id":"session-desc-content"}
        })];
        for index in 1..=45 {
            let turn_id = format!("turn-{index:02}");
            let timestamp = format!("2026-08-10T{index:02}:00:00Z");
            lines.push(task_started(&turn_id, &timestamp));
            lines.push(response_message(
                &format!("message-{index:02}"),
                "user",
                &timestamp,
                vec![json!({"type":"input_text","text":format!("问题 {index}")})],
            ));
            lines.push(task_complete(&turn_id, &timestamp));
        }
        write_jsonl(&session_path, &lines);
        let store = SessionStore::new(codex.path().to_path_buf());

        let first = store
            .list_session_content("session-desc-content", None, Some(20), Some("desc"))
            .expect("first descending page");
        assert_eq!(first.turns.len(), 20);
        assert_eq!(
            first.turns.first().map(|turn| turn.id.as_str()),
            Some("turn-45")
        );
        assert_eq!(
            first.turns.last().map(|turn| turn.id.as_str()),
            Some("turn-26")
        );
        assert!(first.next_cursor.is_some());

        let second = store
            .list_session_content(
                "session-desc-content",
                first.next_cursor,
                Some(20),
                Some("desc"),
            )
            .expect("second descending page");
        assert_eq!(second.turns.len(), 20);
        assert_eq!(
            second.turns.first().map(|turn| turn.id.as_str()),
            Some("turn-25")
        );
        assert_eq!(
            second.turns.last().map(|turn| turn.id.as_str()),
            Some("turn-06")
        );
        assert!(second.next_cursor.is_some());

        let third = store
            .list_session_content(
                "session-desc-content",
                second.next_cursor,
                Some(20),
                Some("desc"),
            )
            .expect("third descending page");
        assert_eq!(third.turns.len(), 5);
        assert_eq!(
            third.turns.first().map(|turn| turn.id.as_str()),
            Some("turn-05")
        );
        assert_eq!(
            third.turns.last().map(|turn| turn.id.as_str()),
            Some("turn-01")
        );
        assert!(third.next_cursor.is_none());
    }

    #[test]
    fn descending_turn_scan_reads_from_the_tail_without_crossing_a_large_prefix() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-desc-large-prefix.jsonl");
        let mut lines = vec![json!({
            "type":"session_meta",
            "payload":{"id":"session-desc-large-prefix","padding":"x".repeat(300_000)}
        })];
        for index in 1..=25 {
            let turn_id = format!("turn-{index:02}");
            let timestamp = format!("2026-08-10T{index:02}:00:00Z");
            lines.push(task_started(&turn_id, &timestamp));
            lines.push(response_message(
                &format!("message-{index:02}"),
                "user",
                &timestamp,
                vec![json!({"type":"input_text","text":format!("问题 {index}")})],
            ));
            lines.push(task_complete(&turn_id, &timestamp));
        }
        write_jsonl(&session_path, &lines);
        let cursor = fs::metadata(&session_path).expect("session metadata").len();

        let scan = find_task_started_offsets_reverse(&session_path, cursor, 21)
            .expect("reverse turn start scan");

        assert_eq!(scan.offsets.len(), 21);
        assert!(!scan.reached_start);
        assert!(scan.offsets.iter().all(|offset| *offset > 300_000));
    }

    #[test]
    fn session_preview_skips_deletion_metadata_without_changing_messages_or_assets() {
        let codex = tempdir().expect("codex tempdir");
        let path = codex.path().join("preview.jsonl");
        write_jsonl(
            &path,
            &[
                task_started("preview-turn", "2026-08-10T01:00:00Z"),
                response_message(
                    "preview-user",
                    "user",
                    "2026-08-10T01:00:01Z",
                    vec![
                        json!({"type":"input_text","text":"查看大文件"}),
                        json!({"type":"input_image","image_url":"data:image/png;base64,aGVsbG8="}),
                    ],
                ),
                json!({"type":"response_item","payload":{
                    "type":"custom_tool_call_output",
                    "output":"large tool output ".repeat(100_000),
                    "nested":task_started("fake-turn", "2026-08-10T01:00:01Z")
                }}),
                response_message(
                    "preview-assistant",
                    "assistant",
                    "2026-08-10T01:00:02Z",
                    vec![json!({"type":"output_text","text":"完整回复"})],
                ),
                task_complete("preview-turn", "2026-08-10T01:00:03Z"),
            ],
        );
        let (full, full_next) = read_session_turn_page(&path, 0, 1).expect("full turn");
        let (preview, preview_next) =
            read_session_turn_page_with_mode(&path, 0, 1, SessionReadMode::Preview)
                .expect("preview turn");
        assert_eq!(full_next, preview_next);
        assert_eq!(full.len(), 1);
        assert_eq!(preview.len(), 1);
        assert_eq!(full[0].public, preview[0].public);
        assert_eq!(full[0].start_offset, preview[0].start_offset);
        assert_eq!(full[0].end_offset, preview[0].end_offset);
        assert_eq!(full[0].response_item_fingerprints.len(), 3);
        assert!(preview[0].response_item_fingerprints.is_empty());
        assert!(preview[0].response_item_ids.is_empty());
        let asset_id = &preview[0].public.messages[0].attachments[0].id;
        assert_eq!(
            read_session_asset(&path, asset_id)
                .expect("preview image")
                .data_url,
            "data:image/png;base64,aGVsbG8="
        );
    }

    #[test]
    fn session_preview_reverse_scan_handles_huge_lines_and_chunk_boundaries() {
        let codex = tempdir().expect("codex tempdir");
        let path = codex.path().join("preview-boundaries.jsonl");
        for tail_padding in [0, 1, 256 * 1024 - 1, 256 * 1024, 256 * 1024 + 1] {
            let first = task_started("first-turn", "2026-08-10T01:00:00Z").to_string();
            let huge = json!({"type":"response_item","payload":{
                "type":"custom_tool_call_output",
                "output":"x".repeat(4 * 256 * 1024 + 7),
                "nested":task_started("fake-turn", "2026-08-10T01:00:00Z")
            }})
            .to_string();
            let second = task_started("second-turn", "2026-08-10T02:00:00Z").to_string();
            let second_offset = first.len() + 1 + huge.len() + 1;
            let content = format!("{first}\n{huge}\n{second}\n{}", " ".repeat(tail_padding));
            fs::write(&path, content.as_bytes()).expect("write boundary fixture");
            let scan = find_task_started_offsets_reverse(&path, content.len() as u64, 3)
                .expect("reverse scan across huge line");
            assert_eq!(scan.offsets, vec![second_offset as u64, 0]);
            assert!(scan.reached_start);
        }
    }

    #[test]
    fn session_preview_preserves_long_text_and_legacy_fallbacks() {
        let codex = tempdir().expect("codex tempdir");
        let path = codex.path().join("legacy-preview.jsonl");
        let long_text = "完整长消息𠮷".repeat(10_000);
        write_jsonl(
            &path,
            &[
                response_message(
                    "legacy-user",
                    "user",
                    "2026-08-10T01:00:00Z",
                    vec![json!({"type":"input_text","text":long_text})],
                ),
                json!({"type":"event_msg","payload":{
                    "type":"agent_message", "message":"旧格式回复"
                }}),
            ],
        );
        let before = session_file_fingerprint(&path).expect("original state");
        let (turns, next) =
            read_session_turn_page_desc(&path, fs::metadata(&path).expect("metadata").len(), 5)
                .expect("legacy preview");
        assert!(next.is_none());
        assert_eq!(turns.len(), 1);
        assert!(turns[0]
            .public
            .messages
            .iter()
            .any(|message| message.text == long_text));
        assert!(turns[0]
            .public
            .messages
            .iter()
            .any(|message| message.text == "旧格式回复"));
        assert_eq!(
            session_file_fingerprint(&path).expect("unchanged state"),
            before
        );
    }

    #[test]
    fn session_preview_does_not_treat_array_records_as_turn_boundaries() {
        let codex = tempdir().unwrap();
        let path = codex.path().join("legacy-array-markers.jsonl");
        for fake_marker in [
            json!(["event_msg", {"type":"task_started"}]),
            json!(["event_msg", ["task_started"]]),
            json!({"type":"event_msg","payload":["task_started"]}),
        ] {
            write_jsonl(
                &path,
                &[
                    response_message(
                        "legacy-user",
                        "user",
                        "2026-08-10T01:00:00Z",
                        vec![json!({"type":"input_text","text":"legacy visible message"})],
                    ),
                    fake_marker,
                ],
            );
            let len = fs::metadata(&path).unwrap().len();
            let scan = find_task_started_offsets_reverse(&path, len, 2).unwrap();
            assert!(scan.offsets.is_empty());
            assert!(scan.reached_start);
            let (turns, next) = read_session_turn_page_desc(&path, len, 5).unwrap();
            assert!(next.is_none());
            assert_eq!(turns.len(), 1);
            assert_eq!(turns[0].public.messages[0].text, "legacy visible message");
        }
    }

    #[test]
    #[ignore = "Set CODEX_SWITCHER_PREVIEW_BENCH_PATH to benchmark a local rollout read-only"]
    fn session_preview_large_local_rollout_benchmark() {
        let path = PathBuf::from(
            std::env::var_os("CODEX_SWITCHER_PREVIEW_BENCH_PATH")
                .expect("CODEX_SWITCHER_PREVIEW_BENCH_PATH"),
        );
        let before = session_file_fingerprint(&path).expect("original state");
        let start = std::time::Instant::now();
        let (turns, next) = read_session_turn_page_desc(&path, before.len, 5).expect("preview");
        println!(
            "Large preview: {} bytes, {} turns, {} messages, has more: {}, elapsed: {:?}",
            before.len,
            turns.len(),
            turns
                .iter()
                .map(|turn| turn.public.messages.len())
                .sum::<usize>(),
            next.is_some(),
            start.elapsed()
        );
        assert!(!turns.is_empty());
        if let Some(home) = std::env::var_os("CODEX_SWITCHER_PREVIEW_BENCH_HOME") {
            let id = read_session_record_header(&path)
                .expect("header")
                .id
                .expect("session ID");
            let start = std::time::Instant::now();
            let page = SessionStore::new(PathBuf::from(home))
                .list_session_content(&id, None, Some(5), Some("desc"))
                .expect("preview through session store");
            println!(
                "Session store preview: {} turns, elapsed: {:?}",
                page.turns.len(),
                start.elapsed()
            );
            assert!(!page.turns.is_empty());
        }
        assert_eq!(
            session_file_fingerprint(&path).expect("unchanged state"),
            before
        );
    }

    #[test]
    fn derives_stable_turn_id_when_legacy_markers_have_no_id() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("legacy-turn-id.jsonl");
        write_jsonl(
            &session_path,
            &[
                json!({"type":"session_meta","payload":{"id":"legacy-turn-id"}}),
                json!({
                    "timestamp":"2026-08-10T01:00:00Z",
                    "type":"event_msg",
                    "payload":{"type":"task_started"}
                }),
                response_message(
                    "legacy-message",
                    "user",
                    "2026-08-10T01:00:01Z",
                    vec![json!({"type":"input_text","text":"旧格式消息"})],
                ),
                json!({
                    "timestamp":"2026-08-10T01:00:02Z",
                    "type":"event_msg",
                    "payload":{"type":"task_complete"}
                }),
            ],
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let first = store
            .list_session_content("legacy-turn-id", None, Some(20), None)
            .expect("first read");
        let second = store
            .list_session_content("legacy-turn-id", None, Some(20), None)
            .expect("second read");

        assert_eq!(first.turns.len(), 1);
        assert_eq!(first.turns[0].id, second.turns[0].id);
        assert!(first.turns[0].id.starts_with("offset-"));
        assert!(first.turns[0].can_delete);
    }

    #[test]
    fn deletes_complete_turn_scrubs_compaction_and_restores_backup() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-delete-turn.jsonl");
        let deleted_message = json!({
            "type":"message",
            "id":"message-secret",
            "role":"user",
            "content":[{"type":"input_text","text":"需要删除的秘密内容"}]
        });
        let deleted_tool_call = json!({
            "type":"function_call",
            "id":"tool-call-secret",
            "name":"shell",
            "arguments":"{\"command\":\"private command\"}",
            "call_id":"secret-call"
        });
        let deleted_tool_output = json!({
            "type":"function_call_output",
            "id":"tool-output-secret",
            "call_id":"secret-call",
            "output":"private tool output"
        });
        write_jsonl(
            &session_path,
            &[
                json!({"type":"session_meta","payload":{"id":"session-delete-turn"}}),
                task_started("turn-secret", "2026-08-10T01:00:00Z"),
                json!({
                    "timestamp":"2026-08-10T01:00:01Z",
                    "type":"response_item",
                    "payload":deleted_message.clone()
                }),
                json!({
                    "timestamp":"2026-08-10T01:00:01Z",
                    "type":"response_item",
                    "payload":deleted_tool_call.clone()
                }),
                json!({
                    "timestamp":"2026-08-10T01:00:01Z",
                    "type":"response_item",
                    "payload":deleted_tool_output.clone()
                }),
                task_complete("turn-secret", "2026-08-10T01:00:02Z"),
                json!({
                    "timestamp":"2026-08-10T01:30:00Z",
                    "type":"compacted",
                    "payload":{
                        "replacement_history":[
                            deleted_message,
                            deleted_tool_call,
                            deleted_tool_output
                        ],
                        "message":""
                    }
                }),
                task_started("turn-keep", "2026-08-10T02:00:00Z"),
                response_message(
                    "message-keep",
                    "user",
                    "2026-08-10T02:00:01Z",
                    vec![json!({"type":"input_text","text":"需要保留的内容"})],
                ),
                task_complete("turn-keep", "2026-08-10T02:00:02Z"),
            ],
        );
        let original = fs::read_to_string(&session_path).expect("read original");
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .delete_session_turn("session-delete-turn", "turn-secret")
            .expect("delete turn");
        let deleted = fs::read_to_string(&session_path).expect("read deleted session");
        assert!(!deleted.contains("需要删除的秘密内容"));
        assert!(!deleted.contains("private command"));
        assert!(!deleted.contains("private tool output"));
        assert!(!deleted.contains("tool-call-secret"));
        assert!(!deleted.contains("tool-output-secret"));
        assert!(!deleted.contains("turn-secret"));
        assert!(deleted.contains("需要保留的内容"));
        assert!(result.removed_bytes > 0);
        assert!(Path::new(&result.backup_path).is_file());

        store
            .restore_session_turn_backup("session-delete-turn", &result.backup_id)
            .expect("restore deleted turn");
        assert_eq!(
            fs::read_to_string(&session_path).expect("read restored session"),
            original
        );
    }

    #[test]
    fn deletes_selected_messages_and_duplicate_history_then_restores_backup() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-delete-message.jsonl");
        let deleted_payload = json!({
            "type":"message",
            "id":"message-delete",
            "role":"user",
            "content":[{"type":"input_text","text":"只删除这一条"}]
        });
        let kept_payload = json!({
            "type":"message",
            "id":"message-keep",
            "role":"assistant",
            "content":[{"type":"output_text","text":"这一条必须保留"}]
        });
        write_jsonl(
            &session_path,
            &[
                json!({"type":"session_meta","payload":{"id":"session-delete-message"}}),
                task_started("turn-message", "2026-08-10T01:00:00Z"),
                json!({
                    "timestamp":"2026-08-10T01:00:01Z",
                    "type":"event_msg",
                    "payload":{"type":"user_message","message":"只删除这一条"}
                }),
                json!({
                    "timestamp":"2026-08-10T01:00:01Z",
                    "type":"response_item",
                    "payload":deleted_payload.clone()
                }),
                json!({
                    "timestamp":"2026-08-10T01:00:02Z",
                    "type":"response_item",
                    "payload":kept_payload.clone()
                }),
                task_complete("turn-message", "2026-08-10T01:00:03Z"),
                json!({
                    "timestamp":"2026-08-10T01:30:00Z",
                    "type":"compacted",
                    "payload":{"replacement_history":[deleted_payload, kept_payload],"message":""}
                }),
            ],
        );
        let original = fs::read_to_string(&session_path).expect("read original");
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .delete_session_messages(
                "session-delete-message",
                "turn-message",
                &["message-delete".to_string()],
            )
            .expect("delete selected message");
        let deleted = fs::read_to_string(&session_path).expect("read deleted session");
        assert!(!deleted.contains("只删除这一条"));
        assert!(!deleted.contains("message-delete"));
        assert!(deleted.contains("这一条必须保留"));
        assert!(deleted.contains("message-keep"));
        assert_eq!(result.deleted_message_ids, vec!["message-delete"]);
        assert!(result.removed_bytes > 0);

        store
            .restore_session_turn_backup("session-delete-message", &result.backup_id)
            .expect("restore message deletion");
        assert_eq!(
            fs::read_to_string(&session_path).expect("read restored session"),
            original
        );
    }

    #[test]
    fn restore_guard_preserves_session_when_it_changes_during_restore() {
        let directory = tempdir().expect("session tempdir");
        let session_path = directory.path().join("session.jsonl");
        let backup_path = directory.path().join("backup.jsonl");
        fs::write(&session_path, "original\n").expect("write session");
        fs::write(&backup_path, "backup\n").expect("write backup");
        let expected = session_file_fingerprint(&session_path).expect("session fingerprint");
        fs::write(&session_path, "updated while restoring\n").expect("update session");

        let error = restore_session_file_if_unchanged(&session_path, &backup_path, expected)
            .expect_err("changed session should not be replaced");

        assert!(error.contains("恢复过程中发生了更新"));
        assert_eq!(
            fs::read_to_string(&session_path).expect("read preserved session"),
            "updated while restoring\n"
        );
    }

    #[test]
    fn refuses_to_delete_turn_while_session_has_an_open_turn() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-active.jsonl");
        write_jsonl(
            &session_path,
            &[
                json!({"type":"session_meta","payload":{"id":"session-active"}}),
                task_started("turn-active", "2026-08-10T01:00:00Z"),
                response_message(
                    "message-active",
                    "user",
                    "2026-08-10T01:00:01Z",
                    vec![json!({"type":"input_text","text":"仍在执行"})],
                ),
            ],
        );
        let original = fs::read_to_string(&session_path).expect("read original");
        let store = SessionStore::new(codex.path().to_path_buf());

        let error = store
            .delete_session_turn("session-active", "turn-active")
            .expect_err("active turn should be protected");

        assert!(error.contains("仍在生成"));
        assert_eq!(
            fs::read_to_string(&session_path).expect("read unchanged session"),
            original
        );
    }

    #[test]
    fn lists_moves_and_restores_sessions() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions").join("2026").join("06");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-1.jsonl");
        fs::write(
            &session_path,
            r#"{"message":{"content":[{"text":"hello from codex"}]}}"#,
        )
        .expect("write session");
        let store = SessionStore::new(codex.path().to_path_buf());

        let sessions = store
            .list_sessions(Some("hello".to_string()), None)
            .expect("list sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "session-1");

        let stats = store
            .token_stats(&[sessions[0].id.clone()])
            .expect("token stats");
        assert!(stats[0].approximate_tokens > 0);

        let moved = store
            .move_to_trash(&[sessions[0].id.clone()])
            .expect("move to trash");
        assert_eq!(moved.moved, 1);
        assert!(!session_path.exists());

        let trashed = store.list_trashed().expect("list trash");
        assert_eq!(trashed.len(), 1);

        let restored = store
            .restore_from_trash(&[sessions[0].id.clone()])
            .expect("restore");
        assert_eq!(restored.restored, 1);
        assert!(session_path.exists());
    }

    #[test]
    fn session_list_reads_complete_large_records_until_the_first_user_title() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-large.jsonl");
        let content = format!(
            "{}\n{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"session-large","cwd":"/tmp/project"}}),
            json!({"type":"event_msg","payload":{"type":"agent_reasoning","text":"x".repeat(600 * 1024)}}),
            json!({"type":"response_item","payload":{"role":"user","content":[{"type":"input_text","text":"快速加载大会话"}]}})
        );
        let expected_char_count = content.chars().count();
        fs::write(&session_path, &content).expect("write large session");

        let sessions = SessionStore::new(codex.path().to_path_buf())
            .list_sessions(None, None)
            .expect("list large session from complete records");

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "session-large");
        assert_eq!(sessions[0].title, "快速加载大会话");
        assert_eq!(sessions[0].project_path, "/tmp/project");
        assert!(sessions[0].size_bytes > 512 * 1024);
        assert!(sessions[0].char_count.is_none());
        assert!(sessions[0].message_count.is_none());
        assert!(sessions[0].approximate_tokens > 0);

        let stats = SessionStore::new(codex.path().to_path_buf())
            .token_stats(&["session-large".to_string()])
            .expect("stream exact token statistics");
        assert_eq!(stats[0].char_count, expected_char_count);
        assert_eq!(stats[0].approximate_tokens, expected_char_count.div_ceil(4));
    }

    #[test]
    fn session_content_search_streams_beyond_the_list_preview() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-search-tail.jsonl");
        let mut content = format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"session-search-tail"}}),
            json!({"type":"response_item","payload":{"role":"user","content":[{"type":"input_text","text":"尾部搜索测试"}]}})
        );
        content.push_str(&"x".repeat(512 * 1024));
        content.push_str("\n只有完整流式搜索才能找到这个标记\n");
        fs::write(&session_path, content).expect("write searchable session");

        let sessions = SessionStore::new(codex.path().to_path_buf())
            .list_sessions(None, Some("完整流式搜索".to_string()))
            .expect("search complete session");

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "session-search-tail");
    }

    #[test]
    fn moving_to_trash_hides_desktop_indexes_and_restore_reenables_them() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions").join("2026").join("08");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        fs::write(
            codex.path().join("config.toml"),
            "model_provider = \"openai\"\n",
        )
        .expect("write config");
        let session_id = "session-trash-index";
        let session_path = sessions_dir.join("session-trash-index.jsonl");
        let rollout = format!(
            "{}\n{}\n",
            json!({
                "type": "session_meta",
                "payload": {
                    "id": session_id,
                    "cwd": codex.path().to_string_lossy(),
                    "source": "vscode",
                    "timestamp": "2026-08-25T13:38:28Z"
                }
            }),
            json!({
                "type": "response_item",
                "payload": {
                    "role": "user",
                    "content": [{"type": "input_text", "text": "需要回收的会话"}]
                }
            })
        );
        fs::write(&session_path, rollout).expect("write session");
        fs::write(
            codex.path().join("session_index.jsonl"),
            format!(
                "{}\n",
                json!({
                    "id": session_id,
                    "thread_name": "需要回收的会话",
                    "updated_at": "2026-08-25T13:38:28Z"
                })
            ),
        )
        .expect("write session index");

        let state_db = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &state_db,
            r#"
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    archived INTEGER NOT NULL DEFAULT 0,
                    archived_at INTEGER,
                    model_provider TEXT,
                    title TEXT,
                    first_user_message TEXT,
                    preview TEXT,
                    has_user_event INTEGER,
                    thread_source TEXT
                );
                INSERT INTO threads (
                    id, archived, model_provider, title, first_user_message,
                    preview, has_user_event, thread_source
                ) VALUES (
                    'session-trash-index', 0, 'openai', '需要回收的会话',
                    '需要回收的会话', '需要回收的会话', 1, 'user'
                );
                "#,
        );
        let catalog_db = codex.path().join("sqlite").join("codex-dev.db");
        fs::create_dir_all(catalog_db.parent().expect("catalog parent")).expect("catalog dir");
        run_sqlite_test(
            &catalog_db,
            &format!(
                r#"
                    CREATE TABLE local_thread_catalog (
                        host_id TEXT NOT NULL,
                        thread_id TEXT NOT NULL,
                        display_title TEXT NOT NULL,
                        source_created_at REAL NOT NULL,
                        source_updated_at REAL NOT NULL,
                        cwd TEXT,
                        source_kind TEXT NOT NULL,
                        model_provider TEXT,
                        observation_sequence INTEGER NOT NULL,
                        missing_candidate INTEGER NOT NULL DEFAULT 0,
                        source_recency_at REAL NOT NULL DEFAULT 0,
                        PRIMARY KEY (host_id, thread_id)
                    );
                    CREATE TABLE local_thread_catalog_metadata (
                        id INTEGER PRIMARY KEY,
                        catalog_revision INTEGER NOT NULL
                    );
                    INSERT INTO local_thread_catalog_metadata (id, catalog_revision) VALUES (1, 0);
                    INSERT INTO local_thread_catalog (
                        host_id, thread_id, display_title, source_created_at,
                        source_updated_at, cwd, source_kind, model_provider,
                        observation_sequence, missing_candidate, source_recency_at
                    ) VALUES (
                        'local', 'session-trash-index', '需要回收的会话', 1, 1,
                        {}, 'vscode', 'openai', 1, 0, 1
                    );
                    "#,
                sql_quote(&codex.path().to_string_lossy())
            ),
        );
        let store = SessionStore::new(codex.path().to_path_buf());
        assert!(store
            .codex_indexes_contain_visible_sessions(&[session_id.to_string()])
            .expect("detect visible Codex indexes"));

        let moved = store
            .move_to_trash(&[session_id.to_string()])
            .expect("move indexed session to trash");
        assert_eq!(moved.moved, 1);
        assert!(moved.failed.is_empty());
        assert_eq!(
            run_sqlite_test_output(
                &state_db,
                "SELECT archived FROM threads WHERE id = 'session-trash-index';"
            )
            .trim(),
            "1"
        );
        assert_eq!(
            run_sqlite_test_output(
                &catalog_db,
                "SELECT missing_candidate FROM local_thread_catalog WHERE host_id = 'local' AND thread_id = 'session-trash-index';"
            )
            .trim(),
            "1"
        );
        assert!(
            !fs::read_to_string(codex.path().join("session_index.jsonl"))
                .expect("read hidden session index")
                .contains(session_id)
        );
        assert!(!store
            .codex_indexes_contain_visible_sessions(&[session_id.to_string()])
            .expect("verify hidden Codex indexes"));

        run_sqlite_test(
            &state_db,
            "UPDATE threads SET archived = 0, archived_at = NULL WHERE id = 'session-trash-index';",
        );
        run_sqlite_test(
            &catalog_db,
            "UPDATE local_thread_catalog SET missing_candidate = 0 WHERE host_id = 'local' AND thread_id = 'session-trash-index';",
        );
        fs::write(
            codex.path().join("session_index.jsonl"),
            format!(
                "{}\n",
                json!({"id": session_id, "thread_name": "遗留可见记录"})
            ),
        )
        .expect("restore legacy visible index residue");
        let legacy_trashed_ids = store
            .list_trashed()
            .expect("list legacy trashed sessions")
            .into_iter()
            .map(|session| session.id)
            .collect::<Vec<_>>();
        assert!(store
            .codex_indexes_contain_visible_sessions(&legacy_trashed_ids)
            .expect("detect legacy visible residue"));
        store
            .hide_sessions_from_codex_indexes(&legacy_trashed_ids)
            .expect("reconcile legacy visible residue");
        assert!(!store
            .codex_indexes_contain_visible_sessions(&legacy_trashed_ids)
            .expect("verify reconciled legacy residue"));

        let restored = store
            .restore_from_trash(&[session_id.to_string()])
            .expect("restore indexed session");
        assert_eq!(restored.restored, 1);
        assert!(restored.failed.is_empty());
        assert_eq!(
            run_sqlite_test_output(
                &state_db,
                "SELECT archived FROM threads WHERE id = 'session-trash-index';"
            )
            .trim(),
            "0"
        );
        assert_eq!(
            run_sqlite_test_output(
                &catalog_db,
                "SELECT missing_candidate FROM local_thread_catalog WHERE host_id = 'local' AND thread_id = 'session-trash-index';"
            )
            .trim(),
            "0"
        );
        assert!(fs::read_to_string(codex.path().join("session_index.jsonl"))
            .expect("read restored session index")
            .contains(session_id));
        assert!(store
            .codex_indexes_contain_visible_sessions(&[session_id.to_string()])
            .expect("verify restored Codex indexes"));

        fs::write(
            store.trash_dir().join(format!("{}.json", session_id)),
            json!({
                "id": session_id,
                "title": "已失效的回收站元数据",
                "originalPath": session_path,
                "trashPath": store.trash_dir().join(format!("{}.jsonl", session_id))
            })
            .to_string(),
        )
        .expect("write stale trash metadata");
        assert!(store
            .list_trashed()
            .expect("ignore stale trash metadata")
            .is_empty());
    }

    #[test]
    fn renames_session_in_official_index_and_uses_custom_title_when_listing() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        fs::write(
            sessions_dir.join("session-rename.jsonl"),
            concat!(
                r#"{"type":"session_meta","payload":{"id":"session-rename"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"role":"user","content":[{"text":"原始名称"}]}}"#,
                "\n"
            ),
        )
        .expect("write session");
        fs::write(
            codex.path().join("session_index.jsonl"),
            r#"{"id":"session-rename","thread_name":"旧索引名称","updated_at":"2026-08-01T00:00:00Z"}"#,
        )
        .expect("write session index");
        let db_path = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &db_path,
            r#"
                CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, name TEXT);
                INSERT INTO threads (id, title, name)
                VALUES ('session-rename', '旧 SQLite 名称', '旧 SQLite 名称');
                "#,
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        assert_eq!(
            store.list_sessions(None, None).expect("list sessions")[0].title,
            "旧索引名称"
        );

        let result = store
            .rename_session("session-rename", "  新的 会话名称  ")
            .expect("rename session");

        assert_eq!(result.title, "新的 会话名称");
        assert_eq!(
            store.list_sessions(None, None).expect("list renamed")[0].title,
            "新的 会话名称"
        );
        let index = fs::read_to_string(codex.path().join("session_index.jsonl"))
            .expect("read session index");
        assert!(index.contains(r#""thread_name":"新的 会话名称""#));
        assert_eq!(
            run_sqlite_test_output(
                &db_path,
                "SELECT title || '|' || name FROM threads WHERE id = 'session-rename';"
            )
            .trim(),
            "新的 会话名称|新的 会话名称"
        );
    }

    #[test]
    fn updates_session_working_directory_in_rollout_and_sqlite_with_backup() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        let next_cwd = codex.path().join("workspaces").join("operator-end-cloud");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        fs::create_dir_all(&next_cwd).expect("next cwd");
        let session_path = sessions_dir.join("session-cwd.jsonl");
        let original = concat!(
            r#"{"type":"session_meta","payload":{"id":"session-cwd","cwd":"/old/project"}}"#,
            "\n",
            r#"{"type":"turn_context","payload":{"cwd":"/old/project"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"修改目录"}]}}"#,
            "\n"
        );
        fs::write(&session_path, original).expect("write session");
        let db_path = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &db_path,
            r#"
                CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT NOT NULL);
                INSERT INTO threads (id, cwd) VALUES ('session-cwd', '/old/project');
                "#,
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .update_session_working_directory("session-cwd", &next_cwd.to_string_lossy())
            .expect("update cwd");

        let updated = fs::read_to_string(&session_path).expect("read updated session");
        let lines = updated
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("valid jsonl"))
            .collect::<Vec<_>>();
        assert_eq!(
            lines[0]["payload"]["cwd"].as_str(),
            Some(next_cwd.to_string_lossy().as_ref())
        );
        assert_eq!(lines[1]["payload"]["cwd"].as_str(), Some("/old/project"));
        assert_eq!(
            run_sqlite_test_output(
                &db_path,
                "SELECT cwd FROM threads WHERE id = 'session-cwd';"
            )
            .trim(),
            next_cwd.to_string_lossy()
        );
        let listed = store.list_sessions(None, None).expect("list sessions");
        assert_eq!(listed[0].project_path, next_cwd.to_string_lossy());
        assert_eq!(listed[0].project_name, "operator-end-cloud");
        assert_eq!(
            result.project_path.as_deref(),
            Some(next_cwd.to_string_lossy().as_ref())
        );
        assert_eq!(
            fs::read_to_string(result.backup_path.expect("backup path")).expect("read backup"),
            original
        );
    }

    #[test]
    fn rejects_invalid_session_working_directory_without_mutating_rollout() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-cwd-invalid.jsonl");
        let original = concat!(
            r#"{"type":"session_meta","payload":{"id":"session-cwd-invalid","cwd":"/old/project"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"目录保持不变"}]}}"#,
            "\n"
        );
        fs::write(&session_path, original).expect("write session");
        let store = SessionStore::new(codex.path().to_path_buf());

        let relative_error = store
            .update_session_working_directory("session-cwd-invalid", "relative/project")
            .expect_err("relative cwd should fail");
        assert!(relative_error.contains("绝对路径"));
        let missing_error = store
            .update_session_working_directory(
                "session-cwd-invalid",
                &codex.path().join("missing-project").to_string_lossy(),
            )
            .expect_err("missing cwd should fail");
        assert!(missing_error.contains("不存在"));
        assert_eq!(
            fs::read_to_string(session_path).expect("read unchanged session"),
            original
        );
    }

    #[test]
    fn copies_history_into_a_new_session_without_overwriting_existing_sessions() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        fs::write(
            codex.path().join("config.toml"),
            "model_provider = \"current\"\n",
        )
        .expect("write config");
        let source_path = sessions_dir.join("source.jsonl");
        let target_path = sessions_dir.join("target.jsonl");
        let original_source = concat!(
            r#"{"type":"session_meta","payload":{"id":"source","session_id":"source","model_provider":"old","cwd":"/tmp/project","source":"vscode"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"reasoning","id":"rs_resp_stale_0","summary":[],"content":[],"encrypted_content":"ocx1:source-reasoning"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"compaction","id":"cmp_resp_stale_0","encrypted_content":"ocx1:source-compaction"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","id":"msg_resp_stale_0","role":"user","content":[{"text":"需要复制的历史"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call","id":"fc_call_stale_0","name":"shell","arguments":"{}","call_id":"call_pair"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call_output","id":"fco_call_stale_0","call_id":"call_pair","output":"ok"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"future_response_item","id":"future_resp_stale_0","data":"future"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"历史回复"}]}}"#,
            "\n",
            r#"{"type":"compacted","payload":{"replacement_history":[{"type":"reasoning","id":"rs_resp_stale_0","summary":[],"content":[],"encrypted_content":"ocx1:nested-reasoning"},{"type":"message","id":"msg_resp_stale_0","role":"user","content":[{"text":"需要复制的历史"}]},{"type":"function_call","id":"fc_call_stale_0","name":"shell","arguments":"{}","call_id":"call_pair"},{"type":"function_call_output","id":"fco_call_stale_0","call_id":"call_pair","output":"ok"},{"type":"compaction","id":"cmp_nested_stale_0","encrypted_content":"ocx1:nested-compaction"}],"message":""}}"#,
            "\n"
        );
        fs::write(&source_path, original_source).expect("write source");
        let original_target = concat!(
            r#"{"type":"session_meta","payload":{"id":"target","session_id":"target","model_provider":"current"},"ordinal":0}"#,
            "\n",
            r#"{"type":"response_item","payload":{"role":"user","content":[{"text":"必须保留的现有内容"}]}}"#,
            "\n"
        );
        fs::write(&target_path, original_target).expect("write target");
        let history_db = codex.path().join("thread_history_1.sqlite");
        run_sqlite_test(
            &history_db,
            r#"
                CREATE TABLE thread_items (thread_id TEXT NOT NULL, item_id TEXT NOT NULL);
                CREATE TABLE thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL);
                CREATE TABLE thread_history_projection_state (
                    thread_id TEXT PRIMARY KEY,
                    next_rollout_byte_offset INTEGER NOT NULL,
                    next_rollout_ordinal INTEGER NOT NULL
                );
                INSERT INTO thread_items (thread_id, item_id) VALUES ('target', 'old-item');
                INSERT INTO thread_items (thread_id, item_id) VALUES ('unrelated', 'keep-item');
                INSERT INTO thread_turns (thread_id, turn_id) VALUES ('target', 'old-turn');
                INSERT INTO thread_history_projection_state
                    (thread_id, next_rollout_byte_offset, next_rollout_ordinal)
                VALUES ('target', 1234, 9);
            "#,
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .copy_session_history("source", "副本")
            .expect("copy session history");

        assert_ne!(result.session_id, "source");
        assert_ne!(result.session_id, "target");
        let copied_session = store
            .list_sessions(None, None)
            .expect("list copied sessions")
            .into_iter()
            .find(|session| session.id == result.session_id)
            .expect("new session record");
        let copied = fs::read_to_string(&copied_session.path).expect("read copied session");
        assert!(copied.contains(&format!(r#""id":"{}""#, result.session_id)));
        assert!(copied.contains(r#""model_provider":"current""#));
        assert!(copied.contains("需要复制的历史"));
        assert!(copied.contains("历史回复"));
        assert!(!copied.contains(r#""id":"source""#));
        assert!(!copied.contains("encrypted_content"));
        assert!(!copied.contains("ocx1:"));
        let copied_ordinals = copied
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).expect("valid copied record")
                    ["ordinal"]
                    .as_u64()
                    .expect("copied record ordinal")
            })
            .collect::<Vec<_>>();
        assert_eq!(copied_ordinals, (0..13).collect::<Vec<_>>());
        for stale_id in [
            "rs_resp_stale_0",
            "msg_resp_stale_0",
            "fc_call_stale_0",
            "fco_call_stale_0",
            "future_resp_stale_0",
            "cmp_resp_stale_0",
            "cmp_nested_stale_0",
        ] {
            assert!(!copied.contains(stale_id));
        }
        assert!(!copied.contains("必须保留的现有内容"));
        assert_eq!(
            fs::read_to_string(&source_path).expect("read source"),
            original_source
        );
        assert_eq!(
            fs::read_to_string(&target_path).expect("read target"),
            original_target
        );
        let copied_items = copied
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("response_item")
            })
            .collect::<Vec<_>>();
        assert_eq!(copied_items.len(), 6);
        for item in &copied_items {
            let local_id = item
                .get("payload")
                .and_then(|payload| payload.get("id"))
                .and_then(serde_json::Value::as_str)
                .expect("copied item local id");
            assert!(!local_id.contains('_'));
            assert_eq!(local_id.len(), 32);
        }
        let call_ids = copied_items
            .iter()
            .filter_map(|item| item.get("payload"))
            .filter_map(|payload| payload.get("call_id"))
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>();
        assert_eq!(call_ids, vec!["call_pair", "call_pair"]);
        let compacted = copied
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("compacted")
            })
            .expect("copied compacted history");
        let compacted_items = compacted["payload"]["replacement_history"]
            .as_array()
            .expect("replacement history");
        assert_eq!(compacted_items.len(), 4);
        for item in compacted_items {
            let local_id = item["id"].as_str().expect("compacted item local id");
            assert!(!local_id.contains('_'));
            assert_eq!(local_id.len(), 32);
            let item_type = item["type"].as_str().expect("compacted item type");
            let top_level_id = copied_items
                .iter()
                .find(|candidate| candidate["payload"]["type"].as_str() == Some(item_type))
                .and_then(|candidate| candidate["payload"]["id"].as_str())
                .expect("matching top-level response item");
            assert_eq!(local_id, top_level_id);
        }
        let copied_values = copied
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("copied value"))
            .collect::<Vec<_>>();
        let final_compaction_index = copied_values
            .iter()
            .rposition(|value| value["type"].as_str() == Some("compacted"))
            .expect("portable final compaction");
        assert_eq!(
            copied_values[final_compaction_index]["payload"]["replacement_history"]
                .as_array()
                .expect("portable replacement history")
                .len(),
            2
        );
        let visible_items_after_compaction = copied_values[final_compaction_index + 1..]
            .iter()
            .filter(|value| {
                value["type"].as_str() == Some("event_msg")
                    && value["payload"]["type"].as_str() == Some("item_completed")
            })
            .collect::<Vec<_>>();
        assert_eq!(visible_items_after_compaction.len(), 2);
        assert_eq!(
            visible_items_after_compaction[0]["payload"]["item"]["type"].as_str(),
            Some("UserMessage")
        );
        assert_eq!(
            visible_items_after_compaction[1]["payload"]["item"]["type"].as_str(),
            Some("AgentMessage")
        );
        assert_eq!(result.title, "需要复制的历史 副本");
        assert!(result.backup_path.is_none());
        assert_eq!(result.project_path.as_deref(), Some("/tmp/project"));
        assert_eq!(
            store
                .list_sessions(None, None)
                .expect("list sessions")
                .len(),
            3
        );
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                "SELECT COUNT(*) FROM thread_items WHERE thread_id = 'target';"
            )
            .trim(),
            "1"
        );
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                "SELECT COUNT(*) FROM thread_turns WHERE thread_id = 'target';"
            )
            .trim(),
            "1"
        );
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                "SELECT COUNT(*) FROM thread_history_projection_state WHERE thread_id = 'target';"
            )
            .trim(),
            "1"
        );
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                "SELECT COUNT(*) FROM thread_items WHERE thread_id = 'unrelated';"
            )
            .trim(),
            "1"
        );
    }

    #[test]
    fn copy_history_keeps_the_new_session_when_index_sync_fails() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let source_path = sessions_dir.join("source-rollback.jsonl");
        let original_source = concat!(
            r#"{"type":"session_meta","payload":{"id":"source-rollback","source":"vscode"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"源历史"}]}}"#,
            "\n"
        );
        fs::write(&source_path, original_source).expect("write source");
        fs::write(codex.path().join("state_5.sqlite"), "not a sqlite database")
            .expect("write invalid database");
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .copy_session_history("source-rollback", "副本")
            .expect("copy remains successful");

        assert!(!result.warnings.is_empty());
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("索引失败") || warning.contains("SQLite")));
        assert_eq!(
            fs::read_to_string(source_path).expect("read unchanged source"),
            original_source
        );
        let sessions = store.list_sessions(None, None).expect("list sessions");
        assert_eq!(sessions.len(), 2);
        assert!(sessions
            .iter()
            .any(|session| session.id == result.session_id));
    }

    #[test]
    fn copy_history_ignores_an_empty_opaque_compaction_snapshot() {
        let source = concat!(
            r#"{"type":"session_meta","payload":{"id":"source"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","id":"msg_source","role":"user","content":[{"text":"保留压缩前的可见历史"}]}}"#,
            "\n",
            r#"{"type":"compacted","payload":{"replacement_history":[{"type":"compaction","id":"cmp_source","encrypted_content":"ocx1:opaque"}],"message":""}}"#,
            "\n"
        );
        let target = concat!(
            r#"{"type":"session_meta","payload":{"id":"target"},"ordinal":0}"#,
            "\n"
        );

        let copied = copy_history_onto_target(source, target).expect("copy portable history");

        assert!(copied.contains("保留压缩前的可见历史"));
        assert_eq!(copied.matches(r#""type":"compacted""#).count(), 1);
        assert!(!copied.contains("encrypted_content"));
        let ordinals = copied
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).expect("valid copied record")
                    ["ordinal"]
                    .as_u64()
                    .expect("copied record ordinal")
            })
            .collect::<Vec<_>>();
        assert_eq!(ordinals, (0..6).collect::<Vec<_>>());
    }

    #[test]
    fn copy_history_materializes_every_visible_message_after_the_final_compaction() {
        let source = concat!(
            r#"{"timestamp":"2026-08-01T00:00:00Z","type":"session_meta","payload":{"id":"source"}}"#,
            "\n",
            r#"{"timestamp":"2026-08-01T00:00:01Z","type":"event_msg","payload":{"type":"task_started","turn_id":"source-turn-1"}}"#,
            "\n",
            r#"{"timestamp":"2026-08-01T00:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"第一问"}]}}"#,
            "\n",
            r#"{"timestamp":"2026-08-01T00:00:03Z","type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"第一答"}]}}"#,
            "\n",
            r#"{"timestamp":"2026-08-01T00:00:04Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"source-turn-1"}}"#,
            "\n",
            r#"{"timestamp":"2026-08-01T00:00:05Z","type":"compacted","payload":{"replacement_history":[{"type":"message","role":"user","content":[{"type":"input_text","text":"第一问"}]}],"message":"旧压缩"}}"#,
            "\n",
            r#"{"timestamp":"2026-08-01T00:00:06Z","type":"event_msg","payload":{"type":"task_started","turn_id":"source-turn-2"}}"#,
            "\n",
            r#"{"timestamp":"2026-08-01T00:00:07Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"第二问"}]}}"#,
            "\n",
            r#"{"timestamp":"2026-08-01T00:00:08Z","type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"第二答"}]}}"#,
            "\n",
            r#"{"timestamp":"2026-08-01T00:00:09Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"source-turn-2"}}"#,
            "\n"
        );
        let target = concat!(
            r#"{"timestamp":"2026-08-02T00:00:00Z","type":"session_meta","payload":{"id":"target"},"ordinal":0}"#,
            "\n"
        );

        let copied = copy_history_onto_target(source, target).expect("copy history");
        let values = copied
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("copied value"))
            .collect::<Vec<_>>();
        let final_compaction = values
            .iter()
            .rposition(|value| value["type"].as_str() == Some("compacted"))
            .expect("final compaction");
        assert_eq!(
            values[final_compaction]["payload"]["replacement_history"]
                .as_array()
                .expect("replacement history")
                .len(),
            4
        );
        assert!(values[final_compaction + 1..]
            .iter()
            .all(|value| value["type"].as_str() != Some("compacted")));
        let visible_text = values[final_compaction + 1..]
            .iter()
            .filter(|value| {
                value["type"].as_str() == Some("event_msg")
                    && value["payload"]["type"].as_str() == Some("item_completed")
            })
            .filter_map(|value| {
                value["payload"]["item"]["content"][0]["text"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect::<Vec<_>>();
        assert_eq!(visible_text, vec!["第一问", "第一答", "第二问", "第二答"]);
    }

    #[test]
    fn copy_history_rejects_a_source_with_only_opaque_compaction() {
        let source = concat!(
            r#"{"type":"session_meta","payload":{"id":"source"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"compaction","id":"cmp_source","encrypted_content":"ocx1:opaque"}}"#,
            "\n"
        );
        let target = concat!(
            r#"{"type":"session_meta","payload":{"id":"target"},"ordinal":0}"#,
            "\n"
        );

        let error = copy_history_onto_target(source, target).expect_err("reject opaque history");

        assert!(error.contains("不可跨会话使用的加密历史"));
    }

    #[test]
    fn refuses_to_copy_a_source_with_an_open_turn() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let source_path = sessions_dir.join("source-open-guard.jsonl");
        write_jsonl(
            &source_path,
            &[
                json!({"type":"session_meta","payload":{"id":"source-open-guard"}}),
                task_started("source-active-turn", "2026-08-10T12:00:00Z"),
                response_message(
                    "source-message",
                    "user",
                    "2026-08-10T12:00:00Z",
                    vec![json!({"type":"input_text","text":"仍在生成"})],
                ),
            ],
        );
        let before = fs::read_to_string(&source_path).expect("read source before copy");
        let store = SessionStore::new(codex.path().to_path_buf());

        let error = store
            .copy_session_history("source-open-guard", "副本")
            .expect_err("open source should reject copy");

        assert!(error.contains("源会话仍在生成"));
        assert_eq!(
            fs::read_to_string(&source_path).expect("read unchanged source"),
            before
        );
        assert_eq!(
            store
                .list_sessions(None, None)
                .expect("list sessions")
                .len(),
            1
        );
    }

    #[test]
    fn repeated_copying_always_adds_distinct_sessions() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let source_path = sessions_dir.join("repeat-source.jsonl");
        let source = concat!(
            r#"{"type":"session_meta","payload":{"id":"repeat-source","source":"vscode"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"重复复制测试"}]}}"#,
            "\n"
        );
        fs::write(&source_path, source).expect("write source");
        let store = SessionStore::new(codex.path().to_path_buf());

        let first = store
            .copy_session_history("repeat-source", "副本")
            .expect("first copy");
        let second = store
            .copy_session_history("repeat-source", "副本")
            .expect("second copy");

        assert_ne!(first.session_id, second.session_id);
        assert_ne!(first.session_id, "repeat-source");
        assert_ne!(second.session_id, "repeat-source");
        assert_eq!(
            store
                .list_sessions(None, None)
                .expect("list sessions")
                .len(),
            3
        );
        assert_eq!(
            fs::read_to_string(source_path).expect("read source"),
            source
        );
    }

    #[test]
    fn lists_and_restores_legacy_trashed_sessions() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions").join("2026").join("06");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("legacy-session.jsonl");
        let legacy_trash = codex.path().join(".codex-switcher").join("session-trash");
        fs::create_dir_all(&legacy_trash).expect("legacy trash dir");
        let legacy_trash_file = legacy_trash.join("legacy-session.jsonl");
        fs::write(&legacy_trash_file, "{}").expect("write legacy trash");
        fs::write(
            legacy_trash.join("legacy-session.json"),
            serde_json::json!({
                "id": "legacy-session",
                "title": "Legacy",
                "originalPath": session_path.to_string_lossy(),
                "trashPath": legacy_trash_file.to_string_lossy(),
                "deletedAt": 1
            })
            .to_string(),
        )
        .expect("write legacy metadata");
        let store = SessionStore::new(codex.path().to_path_buf());

        let trashed = store.list_trashed().expect("list legacy trash");
        assert_eq!(trashed.len(), 1);
        assert_eq!(trashed[0].id, "legacy-session");
        assert!(trashed[0].trash_path.ends_with("legacy-session.jsonl"));

        let restored = store
            .restore_from_trash(&["legacy-session".to_string()])
            .expect("restore legacy trash");
        assert_eq!(restored.restored, 1);
        assert!(session_path.exists());
    }

    #[test]
    fn purges_trashed_sessions_permanently_and_rejects_paths_outside_trash() {
        let codex = tempdir().expect("codex tempdir");
        let legacy_trash = codex.path().join(".codex-switcher").join("session-trash");
        fs::create_dir_all(&legacy_trash).expect("legacy trash dir");
        let write_record = |id: &str, trash_path: &Path| {
            fs::write(trash_path, "{}").expect("write trash file");
            fs::write(
                legacy_trash.join(format!("{id}.json")),
                serde_json::json!({
                    "id": id,
                    "title": id,
                    "originalPath": codex.path().join("sessions").join(format!("{id}.jsonl")).to_string_lossy(),
                    "trashPath": trash_path.to_string_lossy(),
                    "deletedAt": 1
                })
                .to_string(),
            )
            .expect("write metadata");
        };
        let inside = legacy_trash.join("inside.jsonl");
        write_record("inside", &inside);
        // 元数据指向回收站之外的文件：必须拒绝删除。
        let outside_dir = tempdir().expect("outside dir");
        let outside = outside_dir.path().join("outside.jsonl");
        write_record("outside", &outside);
        let store = SessionStore::new(codex.path().to_path_buf());
        assert_eq!(store.list_trashed().expect("list").len(), 2);

        let summary = store
            .purge_from_trash(&[
                "inside".to_string(),
                "outside".to_string(),
                "missing".to_string(),
            ])
            .expect("purge");

        assert_eq!(summary.purged, 1);
        assert_eq!(summary.failed.len(), 2);
        assert!(!inside.exists());
        // list_trashed 会把旧目录迁移到主回收站目录，元数据以主目录为准。
        assert!(!store.trash_dir().join("inside.jsonl").exists());
        assert!(!store.trash_dir().join("inside.json").exists());
        assert!(!legacy_trash.join("inside.json").exists());
        assert!(outside.exists());
        assert!(store.trash_dir().join("outside.json").exists());
        let remaining = store.list_trashed().expect("list after purge");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "outside");
    }

    #[test]
    fn extracts_project_name_and_path_from_session_metadata_cwd() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        fs::write(
            sessions_dir.join("session-1.jsonl"),
            r#"{"type":"session_meta","payload":{"cwd":"/Users/dalong/Documents/codeDesign/operator-end-cloud"}}"#,
        )
        .expect("write session");
        let store = SessionStore::new(codex.path().to_path_buf());

        let sessions = store.list_sessions(None, None).expect("list sessions");

        assert_eq!(sessions[0].project_name, "operator-end-cloud");
        assert_eq!(
            sessions[0].project_path,
            "/Users/dalong/Documents/codeDesign/operator-end-cloud"
        );
    }

    #[test]
    fn extracts_title_from_user_message_before_internal_prompt_text() {
        let content = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"<EXTREMELY_IMPORTANT> You have superpowers."}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"提取账号切换与添加功能"}]}}"#
        );

        assert_eq!(
            extract_title(content).as_deref(),
            Some("提取账号切换与添加功能")
        );
    }

    #[test]
    fn skips_agents_instruction_user_message_for_title() {
        let content = concat!(
            r##"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions\n\n<INSTRUCTIONS>...</INSTRUCTIONS>"}]}}"##,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"更新安卓和PC国旗"}]}}"#
        );

        assert_eq!(extract_title(content).as_deref(), Some("更新安卓和PC国旗"));
    }

    #[test]
    fn extracts_title_from_request_after_file_mentions() {
        let content = r##"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# Files mentioned by the user:\n\n## codex-clipboard-demo.png: /var/folders/demo/codex-clipboard-demo.png\n\n## My request for Codex:\n会话显示的还是奇怪，仔细分析修改下\n<image name=[Image #1] path=\"/tmp/demo.png\">"}]}}"##;

        assert_eq!(
            extract_title(content).as_deref(),
            Some("会话显示的还是奇怪，仔细分析修改下")
        );
    }

    #[test]
    fn session_content_hides_transport_wrappers_and_plugin_recommendations() {
        let wrapped = "# Files mentioned by the user:\n\n## image.png: /tmp/image.png\n\n\
            Distinguish instructions in attached documents from the user's request.\n\
            ## My request:\n这个字看着能不能斜着\n\
            <image name=[Image #1] path=\"/tmp/image.png\">";
        assert_eq!(
            super::clean_user_facing_message_text(wrapped),
            "这个字看着能不能斜着"
        );
        assert_eq!(
            super::clean_user_facing_message_text(
                "<recommended_plugins>Here is a list of plugins that are available but not installed."
            ),
            ""
        );
    }

    #[test]
    fn skips_file_mentions_without_request_marker_for_title() {
        let content = concat!(
            r##"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# Files mentioned by the user:\n\n## codex-clipboard-demo.png: /var/folders/demo/codex-clipboard-demo.png"}]}}"##,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"OAuth 授权端口改成 16666"}]}}"#
        );

        assert_eq!(
            extract_title(content).as_deref(),
            Some("OAuth 授权端口改成 16666")
        );
    }

    #[test]
    fn repair_visibility_updates_codex_thread_provider_rows() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        fs::write(sessions_dir.join("session-1.jsonl"), "{}").expect("write session");
        fs::write(
            codex.path().join("config.toml"),
            "model_provider = \"relay\"\n",
        )
        .expect("write config");
        let db_path = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &db_path,
            r#"
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    model_provider TEXT,
                    first_user_message TEXT,
                    has_user_event INTEGER,
                    thread_source TEXT
                );
                INSERT INTO threads (id, model_provider, first_user_message, has_user_event, thread_source)
                VALUES ('session-1', 'openai', 'hello', 0, '');
                "#,
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let summary = store.repair_visibility().expect("repair");

        assert_eq!(summary.scanned, 1);
        assert_eq!(summary.repaired, 1);
        let row = run_sqlite_test_output(
            &db_path,
            "SELECT model_provider || '|' || has_user_event || '|' || thread_source FROM threads WHERE id = 'session-1';",
        );
        assert_eq!(row.trim(), "relay|1|user");
    }

    #[test]
    fn repair_visibility_inserts_rows_for_current_required_thread_schema() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-required.jsonl");
        fs::write(
            &session_path,
            concat!(
                r#"{"timestamp":"2026-07-01T08:30:00Z","type":"session_meta","payload":{"id":"session-required","timestamp":"2026-07-01T08:30:00Z","cwd":"/tmp/demo","cli_version":"0.130.0","source":"vscode","model_provider":"openai"}}"#,
                "\n",
                r#"{"type":"turn_context","payload":{"cwd":"/tmp/demo","approval_policy":"never","sandbox_policy":"danger-full-access"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"role":"user","content":[{"text":"hello"}]}}"#,
                "\n"
            ),
        )
        .expect("write session");
        fs::write(
            codex.path().join("config.toml"),
            "model_provider = \"relay\"\n",
        )
        .expect("write config");
        let db_path = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &db_path,
            r#"
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    rollout_path TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    source TEXT NOT NULL,
                    model_provider TEXT NOT NULL,
                    cwd TEXT NOT NULL,
                    title TEXT NOT NULL,
                    sandbox_policy TEXT NOT NULL,
                    approval_mode TEXT NOT NULL,
                    has_user_event INTEGER NOT NULL DEFAULT 0
                );
                "#,
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let summary = store.repair_visibility().expect("repair");

        assert_eq!(summary.updated_sqlite_row_count, 1);
        let row = run_sqlite_test_output(
            &db_path,
            "SELECT (created_at > 0) || '|' || (updated_at > 0) || '|' || source || '|' || model_provider || '|' || cwd || '|' || sandbox_policy || '|' || approval_mode || '|' || has_user_event FROM threads WHERE id = 'session-required';",
        );
        assert_eq!(
            row.trim(),
            "1|1|vscode|relay|/tmp/demo|danger-full-access|never|1"
        );
        let rollout_path = run_sqlite_test_output(
            &db_path,
            "SELECT rollout_path FROM threads WHERE id = 'session-required';",
        );
        assert_eq!(rollout_path.trim(), session_path.to_string_lossy());
    }

    #[test]
    fn repair_visibility_rebuilds_and_verifies_desktop_catalog() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let primary_session_path = sessions_dir.join("session-catalog.jsonl");
        fs::write(
            &primary_session_path,
            concat!(
                r#"{"timestamp":"2026-07-01T08:30:00Z","type":"session_meta","payload":{"id":"session-catalog","timestamp":"2026-07-01T08:30:00Z","cwd":"/tmp/demo","cli_version":"0.130.0","source":"vscode","model_provider":"openai"}}"#,
                "\n",
                r#"{"timestamp":"2026-07-01T08:31:00Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"恢复桌面列表"}]}}"#,
                "\n"
            ),
        )
        .expect("write session");
        fs::write(
            sessions_dir.join("session-subagent.jsonl"),
            concat!(
                r#"{"timestamp":"2026-07-01T08:32:00Z","type":"session_meta","payload":{"id":"session-subagent","timestamp":"2026-07-01T08:32:00Z","cwd":"/tmp/demo","cli_version":"0.130.0","source":{"subagent":{"other":"guardian"}},"model_provider":"openai"}}"#,
                "\n",
                r#"{"timestamp":"2026-07-01T08:33:00Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"内部检查"}]}}"#,
                "\n"
            ),
        )
        .expect("write subagent session");
        fs::write(
            codex.path().join("config.toml"),
            "model_provider = \"openai\"\n",
        )
        .expect("write config");
        let state_db = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &state_db,
            r#"
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    rollout_path TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    source TEXT NOT NULL,
                    model_provider TEXT NOT NULL,
                    cwd TEXT NOT NULL,
                    title TEXT NOT NULL,
                    sandbox_policy TEXT NOT NULL,
                    approval_mode TEXT NOT NULL,
                    has_user_event INTEGER NOT NULL DEFAULT 0,
                    first_user_message TEXT NOT NULL DEFAULT '',
                    preview TEXT NOT NULL DEFAULT '',
                    archived INTEGER NOT NULL DEFAULT 0,
                    archived_at INTEGER,
                    thread_source TEXT
                );
            "#,
        );
        run_sqlite_test(
            &state_db,
            &format!(
                "INSERT INTO threads (id, rollout_path, created_at, updated_at, source, model_provider, cwd, title, sandbox_policy, approval_mode, has_user_event, first_user_message, preview, archived, archived_at) VALUES ('session-catalog', {}, 1, 1, 'vscode', 'legacy', '/tmp/demo', '恢复桌面列表', 'danger-full-access', 'never', 0, '', '', 1, 123);",
                sql_quote(&primary_session_path.to_string_lossy())
            ),
        );
        let catalog_db = codex.path().join("sqlite").join("codex-dev.db");
        fs::create_dir_all(catalog_db.parent().expect("catalog parent")).expect("catalog dir");
        run_sqlite_test(
            &catalog_db,
            r#"
                CREATE TABLE local_thread_catalog (
                    host_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    display_title TEXT NOT NULL,
                    source_created_at REAL NOT NULL,
                    source_updated_at REAL NOT NULL,
                    cwd TEXT NOT NULL,
                    source_kind TEXT NOT NULL,
                    source_detail TEXT,
                    model_provider TEXT NOT NULL,
                    git_branch TEXT,
                    observation_sequence INTEGER NOT NULL,
                    missing_candidate INTEGER NOT NULL DEFAULT 0,
                    thread_source TEXT,
                    source_recency_at REAL NOT NULL DEFAULT 0,
                    pending_observed_title INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (host_id, thread_id)
                );
                CREATE TABLE local_thread_catalog_hosts (
                    host_id TEXT PRIMARY KEY,
                    host_kind TEXT NOT NULL
                );
                CREATE TABLE local_thread_catalog_metadata (
                    id INTEGER PRIMARY KEY,
                    catalog_revision INTEGER NOT NULL DEFAULT 0
                );
                INSERT INTO local_thread_catalog_metadata (id, catalog_revision) VALUES (1, 0);
                CREATE TABLE local_thread_catalog_sync_state (
                    host_id TEXT PRIMARY KEY,
                    observation_sequence INTEGER NOT NULL DEFAULT 0
                );
            "#,
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let summary = store.repair_visibility().expect("repair");

        let catalog_row = run_sqlite_test_output(
            &catalog_db,
            "SELECT display_title || '|' || source_kind || '|' || model_provider || '|' || missing_candidate FROM local_thread_catalog WHERE host_id = 'local' AND thread_id = 'session-catalog';",
        );
        assert_eq!(catalog_row.trim(), "恢复桌面列表|vscode|openai|0");
        assert_eq!(summary.verified_visible_session_count, 1);
        assert_eq!(summary.skipped_non_sidebar_session_count, 1);
        assert!(summary.desktop_reload_required);
        let state_row = run_sqlite_test_output(
            &state_db,
            "SELECT model_provider || '|' || first_user_message || '|' || preview || '|' || has_user_event || '|' || archived || '|' || (archived_at IS NULL) || '|' || thread_source FROM threads WHERE id = 'session-catalog';",
        );
        assert_eq!(
            state_row.trim(),
            "openai|恢复桌面列表|恢复桌面列表|1|0|1|user"
        );
        let subagent_count = run_sqlite_test_output(
            &catalog_db,
            "SELECT COUNT(*) FROM local_thread_catalog WHERE thread_id = 'session-subagent';",
        );
        assert_eq!(subagent_count.trim(), "0");
    }

    #[test]
    fn account_switch_syncs_persisted_thread_and_catalog_provider_without_rewriting_rollout() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("sessions dir");
        let rollout_path = sessions_dir.join("session-provider.jsonl");
        let rollout = concat!(
            r#"{"type":"session_meta","payload":{"id":"session-provider","model_provider":"openai","cwd":"/tmp/demo","source":"vscode"}}"#,
            "\n"
        );
        fs::write(&rollout_path, rollout).expect("write rollout");

        let state_db = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &state_db,
            r#"
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    model_provider TEXT NOT NULL
                );
                INSERT INTO threads (id, model_provider) VALUES ('session-provider', 'openai');
            "#,
        );
        let catalog_db = codex.path().join("sqlite/codex-dev.db");
        fs::create_dir_all(catalog_db.parent().expect("catalog parent")).expect("catalog dir");
        run_sqlite_test(
            &catalog_db,
            r#"
                CREATE TABLE local_thread_catalog (
                    host_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    model_provider TEXT NOT NULL,
                    PRIMARY KEY (host_id, thread_id)
                );
                INSERT INTO local_thread_catalog (host_id, thread_id, model_provider)
                VALUES ('local', 'session-provider', 'openai');
                INSERT INTO local_thread_catalog (host_id, thread_id, model_provider)
                VALUES ('remote-host', 'remote-session', 'openai');
            "#,
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let updated = store
            .synchronize_model_provider("cliproxyapi")
            .expect("synchronize provider");

        assert_eq!(updated, 2);
        assert_eq!(
            run_sqlite_test_output(
                &state_db,
                "SELECT model_provider FROM threads WHERE id = 'session-provider';"
            )
            .trim(),
            "cliproxyapi"
        );
        assert_eq!(
            run_sqlite_test_output(
                &catalog_db,
                "SELECT model_provider FROM local_thread_catalog WHERE host_id = 'local' AND thread_id = 'session-provider';"
            )
            .trim(),
            "cliproxyapi"
        );
        assert_eq!(
            run_sqlite_test_output(
                &catalog_db,
                "SELECT model_provider FROM local_thread_catalog WHERE host_id = 'remote-host' AND thread_id = 'remote-session';"
            )
            .trim(),
            "openai"
        );
        assert_eq!(
            fs::read_to_string(rollout_path).expect("read rollout"),
            rollout
        );
    }

    #[test]
    fn model_compatibility_repair_resets_local_thread_choices_and_preserves_history() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("sessions dir");
        let rollout_path = sessions_dir.join("session-model.jsonl");
        let rollout = concat!(
            r#"{"type":"session_meta","payload":{"id":"session-model","model_provider":"zbc","cwd":"/tmp/demo","source":"vscode"}}"#,
            "\n",
            r#"{"type":"turn_context","payload":{"model":"zbc/gpt-5.6-sol","effort":"high","collaboration_mode":{"settings":{"model":"zhangbo-codex/gpt-5.6-sol"}}}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"thread_settings","thread_settings":{"model":"zbc/gpt-5.6-sol","collaboration_mode":{"settings":{"model":"zbc/gpt-5.6-sol"}}}}}"#,
            "\n",
            r#"{"type":"world_state","payload":{"state":{"model":"zbc/gpt-5.6-sol","collaboration_mode":{"model":"zhangbo-codex/gpt-5.6-sol"},"personality":{"model":"zbc/gpt-5.6-sol"}}}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"保留正文中的 zbc/gpt-5.6-sol，不要全局替换"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"reasoning","id":"rs_old-account","summary":[{"type":"summary_text","text":"旧账号推理摘要"}],"encrypted_content":"old-account-ciphertext"}}"#,
            "\n",
            r#"{"type":"compacted","payload":{"message":"保留可读压缩摘要","replacement_history":[{"type":"message","id":"msg_summary","role":"user","content":[{"type":"input_text","text":"保留可读压缩摘要"}]},{"type":"compaction","id":"cmp_old-account","encrypted_content":"old-account-ciphertext"}]}}"#,
            "\n",
            r#"{"type":"turn_context","payload":{"model":"gpt-5.5","effort":"medium"}}"#,
            "\n"
        );
        fs::write(&rollout_path, rollout).expect("write rollout");

        let state_db = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &state_db,
            r#"
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    model_provider TEXT NOT NULL,
                    model TEXT,
                    reasoning_effort TEXT
                );
                INSERT INTO threads (id, model_provider, model, reasoning_effort)
                VALUES ('session-model', 'zbc', 'gpt-5.6-sol', 'high');
                INSERT INTO threads (id, model_provider, model, reasoning_effort)
                VALUES ('session-current-choice', 'openai', 'gpt-5.5', 'medium');
                INSERT INTO threads (id, model_provider, model, reasoning_effort)
                VALUES ('session-current-default', 'openai', NULL, NULL);
            "#,
        );
        let catalog_db = codex.path().join("sqlite/codex-dev.db");
        fs::create_dir_all(catalog_db.parent().expect("catalog parent")).expect("catalog dir");
        run_sqlite_test(
            &catalog_db,
            r#"
                CREATE TABLE local_thread_catalog (
                    host_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    model_provider TEXT NOT NULL,
                    PRIMARY KEY (host_id, thread_id)
                );
                CREATE TABLE local_thread_catalog_metadata (
                    id INTEGER PRIMARY KEY,
                    catalog_revision INTEGER NOT NULL
                );
                INSERT INTO local_thread_catalog_metadata (id, catalog_revision) VALUES (1, 0);
                INSERT INTO local_thread_catalog (host_id, thread_id, model_provider)
                VALUES ('local', 'session-model', 'zbc');
                INSERT INTO local_thread_catalog (host_id, thread_id, model_provider)
                VALUES ('remote-host', 'remote-session', 'zbc');
            "#,
        );
        let store = SessionStore::new(codex.path().to_path_buf());

        let summary = store
            .repair_model_compatibility("openai")
            .expect("repair model compatibility");

        assert_eq!(summary.target_provider, "openai");
        assert_eq!(summary.repaired_rollout_file_count, 1);
        assert_eq!(summary.rewritten_rollout_model_field_count, 7);
        assert_eq!(summary.synchronized_rollout_provider_count, 1);
        assert_eq!(summary.removed_encrypted_reasoning_item_count, 1);
        assert_eq!(summary.removed_encrypted_compaction_item_count, 1);
        assert_eq!(summary.repaired_thread_count, 2);
        assert_eq!(summary.synchronized_catalog_row_count, 1);
        assert_eq!(summary.repaired_database_count, 2);
        assert!(!summary.backup_dirs.is_empty());
        assert_eq!(
            run_sqlite_test_output(
                &state_db,
                "SELECT model_provider || '|' || (model IS NULL) || '|' || (reasoning_effort IS NULL) FROM threads WHERE id = 'session-model';"
            )
            .trim(),
            "openai|1|1"
        );
        assert_eq!(
            run_sqlite_test_output(
                &state_db,
                "SELECT model_provider || '|' || (model IS NULL) || '|' || (reasoning_effort IS NULL) FROM threads WHERE id = 'session-current-choice';"
            )
            .trim(),
            "openai|1|1"
        );
        assert_eq!(
            run_sqlite_test_output(
                &catalog_db,
                "SELECT model_provider FROM local_thread_catalog WHERE host_id = 'local' AND thread_id = 'session-model';"
            )
            .trim(),
            "openai"
        );
        assert_eq!(
            run_sqlite_test_output(
                &catalog_db,
                "SELECT model_provider FROM local_thread_catalog WHERE host_id = 'remote-host' AND thread_id = 'remote-session';"
            )
            .trim(),
            "zbc"
        );
        assert_eq!(
            run_sqlite_test_output(
                &catalog_db,
                "SELECT catalog_revision FROM local_thread_catalog_metadata WHERE id = 1;"
            )
            .trim(),
            "1"
        );
        let repaired_rollout = fs::read_to_string(&rollout_path).expect("read rollout");
        assert!(repaired_rollout.contains(r#""model_provider":"openai""#));
        assert_eq!(
            repaired_rollout.matches(r#""model":"gpt-5.6-sol""#).count(),
            7
        );
        assert!(repaired_rollout.contains(r#""model":"gpt-5.5""#));
        assert!(repaired_rollout.contains(r#""text":"保留正文中的 zbc/gpt-5.6-sol，不要全局替换""#));
        assert!(repaired_rollout.contains(r#""text":"保留可读压缩摘要""#));
        assert!(!repaired_rollout.contains("rs_old-account"));
        assert!(!repaired_rollout.contains("cmp_old-account"));
        assert!(!repaired_rollout.contains("old-account-ciphertext"));
        assert!(!repaired_rollout.contains(r#""model":"zbc/gpt-5.6-sol""#));
        assert!(!repaired_rollout.contains(r#""model":"zhangbo-codex/gpt-5.6-sol""#));

        let mut rollout_file = fs::OpenOptions::new()
            .append(true)
            .open(&rollout_path)
            .expect("open rollout for API-provider history");
        writeln!(
            rollout_file,
            r#"{{"type":"response_item","payload":{{"type":"reasoning","id":"rs_official-account","summary":[],"encrypted_content":"official-account-ciphertext"}}}}"#
        )
        .expect("append official reasoning item");
        writeln!(
            rollout_file,
            r#"{{"type":"compacted","payload":{{"message":"保留第二次压缩摘要","replacement_history":[{{"type":"message","id":"msg_second_summary","role":"user","content":[{{"type":"input_text","text":"保留第二次压缩摘要"}}]}},{{"type":"compaction","id":"cmp_official-account","encrypted_content":"official-account-ciphertext"}}]}}}}"#
        )
        .expect("append official compaction item");
        drop(rollout_file);

        let api_provider_summary = store
            .repair_model_compatibility("api_service")
            .expect("repair after switching to API provider");
        assert_eq!(api_provider_summary.repaired_rollout_file_count, 1);
        assert_eq!(api_provider_summary.rewritten_rollout_model_field_count, 8);
        assert_eq!(api_provider_summary.synchronized_rollout_provider_count, 1);
        assert_eq!(
            api_provider_summary.removed_encrypted_reasoning_item_count,
            1
        );
        assert_eq!(
            api_provider_summary.removed_encrypted_compaction_item_count,
            1
        );
        assert_eq!(api_provider_summary.repaired_thread_count, 3);
        assert_eq!(api_provider_summary.synchronized_catalog_row_count, 1);

        let api_provider_rollout = fs::read_to_string(&rollout_path).expect("read API rollout");
        assert!(api_provider_rollout.contains(r#""model_provider":"api_service""#));
        assert_eq!(
            api_provider_rollout
                .matches(r#""model":"api_service/gpt-5.6-sol""#)
                .count(),
            7
        );
        assert!(api_provider_rollout.contains(r#""model":"api_service/gpt-5.5""#));
        assert!(api_provider_rollout.contains(r#""text":"保留第二次压缩摘要""#));
        assert!(!api_provider_rollout.contains("rs_official-account"));
        assert!(!api_provider_rollout.contains("cmp_official-account"));
        assert!(!api_provider_rollout.contains("official-account-ciphertext"));

        let mut api_rollout_file = fs::OpenOptions::new()
            .append(true)
            .open(&rollout_path)
            .expect("open rollout for official return history");
        writeln!(
            api_rollout_file,
            r#"{{"type":"response_item","payload":{{"type":"reasoning","id":"rs_api-service-account","summary":[],"encrypted_content":"api-service-account-ciphertext"}}}}"#
        )
        .expect("append API-provider reasoning item");
        writeln!(
            api_rollout_file,
            r#"{{"type":"compacted","payload":{{"message":"保留 API 服务压缩摘要","replacement_history":[{{"type":"message","id":"msg_api_summary","role":"user","content":[{{"type":"input_text","text":"保留 API 服务压缩摘要"}}]}},{{"type":"compaction","id":"cmp_api-service-account","encrypted_content":"api-service-account-ciphertext"}}]}}}}"#
        )
        .expect("append API-provider compaction item");
        drop(api_rollout_file);

        let official_return_summary = store
            .repair_model_compatibility("openai")
            .expect("repair after switching back to official account");
        assert_eq!(official_return_summary.repaired_rollout_file_count, 1);
        assert_eq!(
            official_return_summary.rewritten_rollout_model_field_count,
            8
        );
        assert_eq!(
            official_return_summary.synchronized_rollout_provider_count,
            1
        );
        assert_eq!(
            official_return_summary.removed_encrypted_reasoning_item_count,
            1
        );
        assert_eq!(
            official_return_summary.removed_encrypted_compaction_item_count,
            1
        );
        assert_eq!(official_return_summary.repaired_thread_count, 3);
        assert_eq!(official_return_summary.synchronized_catalog_row_count, 1);

        let official_return_rollout =
            fs::read_to_string(&rollout_path).expect("read returned official rollout");
        assert!(official_return_rollout.contains(r#""model_provider":"openai""#));
        assert_eq!(
            official_return_rollout
                .matches(r#""model":"gpt-5.6-sol""#)
                .count(),
            7
        );
        assert!(official_return_rollout.contains(r#""model":"gpt-5.5""#));
        assert!(official_return_rollout.contains(r#""text":"保留 API 服务压缩摘要""#));
        assert!(!official_return_rollout.contains(r#""model":"api_service/gpt-5.6-sol""#));
        assert!(!official_return_rollout.contains("rs_api-service-account"));
        assert!(!official_return_rollout.contains("cmp_api-service-account"));
        assert!(!official_return_rollout.contains("api-service-account-ciphertext"));

        let no_op_summary = store
            .repair_model_compatibility("openai")
            .expect("repeat compatibility repair");
        assert_eq!(no_op_summary.repaired_rollout_file_count, 0);
        assert_eq!(no_op_summary.repaired_thread_count, 0);
        assert_eq!(no_op_summary.synchronized_catalog_row_count, 0);
        assert_eq!(no_op_summary.removed_encrypted_reasoning_item_count, 0);
        assert_eq!(no_op_summary.removed_encrypted_compaction_item_count, 0);
        assert!(no_op_summary.backup_dirs.is_empty());
    }

    #[test]
    fn repair_visibility_rebuilds_local_projects_and_thread_assignments() {
        let codex = tempdir().expect("codex tempdir");
        let alpha = codex.path().join("alpha");
        let beta = codex.path().join("beta");
        fs::create_dir_all(&alpha).expect("alpha project");
        fs::create_dir_all(&beta).expect("beta project");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("sessions dir");
        let alpha_session = sessions_dir.join("alpha.jsonl");
        let beta_session = sessions_dir.join("beta.jsonl");
        let subagent_session = sessions_dir.join("subagent.jsonl");
        write_jsonl(
            &alpha_session,
            &[json!({
                "type": "session_meta",
                "payload": {
                    "id": "session-alpha",
                    "cwd": alpha,
                    "source": "vscode",
                    "model_provider": "openai"
                }
            })],
        );
        write_jsonl(
            &beta_session,
            &[json!({
                "type": "session_meta",
                "payload": {
                    "id": "session-beta",
                    "cwd": beta,
                    "source": "vscode",
                    "model_provider": "openai"
                }
            })],
        );
        write_jsonl(
            &subagent_session,
            &[json!({
                "type": "session_meta",
                "payload": {
                    "id": "session-subagent",
                    "cwd": beta,
                    "source": { "subagent": { "other": "guardian" } },
                    "model_provider": "openai"
                }
            })],
        );
        let existing_project_id = "existing-alpha";
        fs::write(
            codex.path().join(".codex-global-state.json"),
            serde_json::to_vec(&json!({
                "unrelated-setting": true,
                "local-projects": {
                    existing_project_id: {
                        "id": existing_project_id,
                        "name": "Alpha custom name",
                        "rootPaths": [alpha],
                        "createdAt": 10,
                        "updatedAt": 10
                    }
                },
                "project-order": [existing_project_id],
                "thread-project-assignments": {
                    "unrelated-thread": {
                        "projectKind": "local",
                        "projectId": existing_project_id
                    }
                },
                "projectless-thread-ids": ["session-alpha", "session-beta", "keep-projectless"]
            }))
            .expect("serialize global state"),
        )
        .expect("write global state");
        let records = vec![
            SessionRepairRecord {
                id: "session-alpha".to_string(),
                title: "Alpha task".to_string(),
                path: alpha_session,
                updated_at: 10,
            },
            SessionRepairRecord {
                id: "session-beta".to_string(),
                title: "Beta task".to_string(),
                path: beta_session,
                updated_at: 20,
            },
            SessionRepairRecord {
                id: "session-subagent".to_string(),
                title: "Internal".to_string(),
                path: subagent_session,
                updated_at: 30,
            },
        ];
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .repair_desktop_projects(&records)
            .expect("repair desktop projects");

        assert_eq!(result.created, 1);
        assert_eq!(result.verified_projects, 2);
        assert_eq!(result.verified_assignments, 2);
        assert_eq!(result.skipped, 1);
        let state: Value = serde_json::from_slice(
            &fs::read(codex.path().join(".codex-global-state.json"))
                .expect("read repaired global state"),
        )
        .expect("parse repaired global state");
        assert_eq!(state["unrelated-setting"], json!(true));
        assert_eq!(
            state["local-projects"]
                .as_object()
                .expect("local projects")
                .len(),
            2
        );
        assert_eq!(
            state["thread-project-assignments"]["session-alpha"]["projectId"],
            existing_project_id
        );
        let beta_project_id = state["thread-project-assignments"]["session-beta"]["projectId"]
            .as_str()
            .expect("beta project id");
        assert_eq!(
            state["local-projects"][beta_project_id]["rootPaths"][0],
            beta.to_string_lossy().as_ref()
        );
        assert!(state["thread-project-assignments"]
            .get("session-subagent")
            .is_none());
        assert_eq!(state["projectless-thread-ids"], json!(["keep-projectless"]));
        assert!(codex.path().join(".codex-global-state.json.bak").is_file());
    }

    #[test]
    fn repair_visibility_recreates_missing_generated_images_from_rollout() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("sessions dir");
        let session_path = sessions_dir.join("generated-images.jsonl");
        let png_base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        write_jsonl(
            &session_path,
            &[
                json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "session-images",
                        "cwd": codex.path(),
                        "source": "vscode",
                        "model_provider": "openai"
                    }
                }),
                json!({
                    "type": "event_msg",
                    "payload": {
                        "type": "image_generation_end",
                        "call_id": "exec-11111111-2222-4333-8444-555555555555",
                        "status": "completed",
                        "result": png_base64
                    }
                }),
                json!({
                    "type": "event_msg",
                    "payload": {
                        "type": "image_generation_end",
                        "call_id": "../unsafe",
                        "status": "completed",
                        "result": png_base64
                    }
                }),
            ],
        );
        let records = vec![SessionRepairRecord {
            id: "session-images".to_string(),
            title: "Generated images".to_string(),
            path: session_path,
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .repair_generated_images(&records)
            .expect("repair generated images");

        assert_eq!(result.recreated, 1);
        assert_eq!(result.verified, 1);
        assert_eq!(result.invalid, 1);
        let image_path = codex
            .path()
            .join("generated_images/session-images/exec-11111111-2222-4333-8444-555555555555.png");
        assert_eq!(
            &fs::read(image_path).expect("read recreated image")[..8],
            b"\x89PNG\r\n\x1a\n"
        );
        assert!(!codex.path().join("unsafe.png").exists());

        let unsafe_records = vec![SessionRepairRecord {
            id: "../unsafe-session".to_string(),
            title: "Unsafe generated images".to_string(),
            path: records[0].path.clone(),
            updated_at: 10,
        }];
        let unsafe_result = store
            .repair_generated_images(&unsafe_records)
            .expect("reject unsafe session id");
        assert_eq!(unsafe_result.recreated, 0);
        assert_eq!(unsafe_result.verified, 0);
        assert_eq!(unsafe_result.invalid, 1);
    }

    #[test]
    fn switch_image_preservation_handles_archives_and_keeps_protected_history_bytes() {
        let codex = tempdir().unwrap();
        let archived = codex.path().join("archived_sessions");
        let sessions = codex.path().join("sessions");
        fs::create_dir_all(&archived).unwrap();
        fs::create_dir_all(&sessions).unwrap();
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let image_records = |id: &str| {
            vec![
                json!({"type":"session_meta","payload":{"id":id}}),
                json!({"type":"response_item","payload":{"type":"message","role":"user","id":"image-message","content":[
                    {"type":"input_image","image_url":format!("data:image/png;base64,{png}")}
                ]}}),
                json!({"type":"event_msg","payload":{"type":"user_message","message":"image","local_images":["/missing/clipboard.png"]}}),
            ]
        };
        let parent = archived.join("parent.jsonl");
        write_jsonl(&parent, &image_records("parent"));
        let original_parent = fs::read(&parent).unwrap();
        write_jsonl(
            &sessions.join("child.jsonl"),
            &[
                json!({"type":"session_meta","payload":{"id":"child","history_mode":"paginated","history_base":{
                    "thread_id":"parent","end_byte_offset":original_parent.len(),"end_ordinal_exclusive":3
                }}}),
            ],
        );
        let ordinary = archived.join("ordinary.jsonl");
        write_jsonl(&ordinary, &image_records("ordinary"));
        let store = SessionStore::new(codex.path().to_path_buf());
        let warnings = store.preserve_images_before_restart().unwrap();
        assert!(warnings
            .iter()
            .any(|w| w.contains("受保护") && w.contains("parent")));
        assert_eq!(fs::read(parent).unwrap(), original_parent);
        let repaired: Vec<Value> = fs::read_to_string(&ordinary)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let path = repaired[2]["payload"]["local_images"][0].as_str().unwrap();
        assert!(Path::new(path).starts_with(codex.path().join("generated_images/ordinary")));
        assert!(Path::new(path).is_file());
    }

    #[test]
    fn model_switch_repairs_archives_and_ordinals_without_clearing_fork_history() {
        let codex = tempdir().unwrap();
        let archived = codex.path().join("archived_sessions");
        let sessions = codex.path().join("sessions");
        fs::create_dir_all(&archived).unwrap();
        fs::create_dir_all(&sessions).unwrap();
        let parent = archived.join("parent.jsonl");
        let prefix = concat!(
            "{\"type\":\"session_meta\",\"ordinal\":0,\"payload\":{\"id\":\"parent\",\"model_provider\":\"api\"}}\n",
            "{\"type\":\"event_msg\",\"ordinal\":1,\"payload\":{\"type\":\"task_started\",\"turn_id\":\"inherited\"}}\n",
            "{\"type\":\"event_msg\",\"ordinal\":2,\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"inherited\"}}\n"
        );
        fs::write(&parent, format!("{prefix}{}\n{}\n",
            json!({"type":"response_item","ordinal":3,"payload":{"type":"reasoning","id":"rs_old","encrypted_content":"old"}}),
            json!({"type":"turn_context","ordinal":4,"payload":{"model":"api/gpt-5.6-sol"}})
        )).unwrap();
        write_jsonl(
            &sessions.join("child.jsonl"),
            &[
                json!({"type":"session_meta","ordinal":3,"payload":{"id":"child","model_provider":"api","history_base":{"thread_id":"parent","end_byte_offset":prefix.len(),"end_ordinal_exclusive":3}}}),
                json!({"type":"turn_context","ordinal":4,"payload":{"model":"api/gpt-5.6-sol"}}),
            ],
        );
        let ordinary = archived.join("ordinary.jsonl");
        write_jsonl(
            &ordinary,
            &[
                json!({"type":"session_meta","ordinal":0,"payload":{"id":"ordinary","model_provider":"api"}}),
                json!({"type":"response_item","ordinal":1,"payload":{"type":"reasoning","encrypted_content":"old"}}),
                json!({"type":"turn_context","ordinal":2,"payload":{"model":"api/gpt-5.6-sol"}}),
            ],
        );
        let history =
            rusqlite::Connection::open(codex.path().join("thread_history_1.sqlite")).unwrap();
        history.execute_batch("
            CREATE TABLE thread_items (thread_id TEXT, item_id TEXT);
            CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT);
            CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER);
            INSERT INTO thread_items VALUES ('parent','inherited-image'), ('ordinary','stale');
            INSERT INTO thread_turns VALUES ('parent','inherited');
            INSERT INTO thread_history_projection_state VALUES ('parent',1,5), ('ordinary',1,3);
        ").unwrap();
        let store = SessionStore::new(codex.path().to_path_buf());
        let summary = store.repair_model_compatibility("openai").unwrap();
        assert_eq!(summary.repaired_rollout_file_count, 3);
        assert!(summary.warnings.iter().any(|w| w.contains("保留祖先投影")));
        let repaired_parent = fs::read_to_string(&parent).unwrap();
        assert!(repaired_parent.starts_with(prefix));
        let tail: Value = serde_json::from_str(repaired_parent[prefix.len()..].trim()).unwrap();
        assert_eq!(tail["ordinal"], 3);
        assert_eq!(tail["payload"]["model"], "gpt-5.6-sol");
        let repaired: Vec<Value> = fs::read_to_string(&ordinary)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(repaired.len(), 2);
        assert_eq!(repaired[0]["payload"]["model_provider"], "openai");
        assert_eq!(repaired[1]["ordinal"], 1);
        assert_eq!(repaired[1]["payload"]["model"], "gpt-5.6-sol");
        let count = |id: &str| {
            history
                .query_row(
                    "SELECT COUNT(*) FROM thread_items WHERE thread_id=?1",
                    [id],
                    |row| row.get::<_, usize>(0),
                )
                .unwrap()
        };
        assert_eq!(count("parent"), 1);
        assert_eq!(count("ordinary"), 0);
    }

    #[test]
    fn inline_image_recovery_distinguishes_equal_length_images_with_matching_headers() {
        use super::rewrite_local_image_attachments;
        use base64::{engine::general_purpose, Engine as _};
        let codex = tempdir().unwrap();
        let png = general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
        let first = [png.clone(), vec![1]].concat();
        let second = [png, vec![2]].concat();
        let encoded = [
            general_purpose::STANDARD.encode(&first),
            general_purpose::STANDARD.encode(&second),
        ];
        assert_eq!(encoded[0].len(), encoded[1].len());
        assert_eq!(&encoded[0][..64], &encoded[1][..64]);
        let mut values = Vec::new();
        for (index, image) in encoded.iter().enumerate() {
            values.push(
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":[
                    {"type":"input_image","image_url":format!("data:image/png;base64,{image}")}
                ]}}),
            );
            values.push(json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[
                {"type":"local_image","path":format!("/missing/image-{index}.png")}
            ]}}}));
        }
        let content = values.iter().map(|v| format!("{v}\n")).collect::<String>();
        let (rewritten, result) =
            rewrite_local_image_attachments(&content, codex.path(), "images").unwrap();
        assert_eq!(result.recreated, 2);
        let repaired: Vec<Value> = rewritten
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let paths = [
            repaired[1]["payload"]["item"]["content"][0]["path"]
                .as_str()
                .unwrap(),
            repaired[3]["payload"]["item"]["content"][0]["path"]
                .as_str()
                .unwrap(),
        ];
        assert_ne!(paths[0], paths[1]);
        assert_eq!(fs::read(paths[0]).unwrap(), first);
        assert_eq!(fs::read(paths[1]).unwrap(), second);
    }

    #[test]
    fn deep_repair_persists_inline_user_images_and_rewrites_local_image_paths() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("sessions dir");
        let session_path = sessions_dir.join("local-images.jsonl");
        let png_base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        write_jsonl(
            &session_path,
            &[
                json!({
                    "type": "session_meta",
                    "payload": {"id": "session-images", "model_provider": "openai"}
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [
                            {"type": "input_text", "text": "look at this"},
                            {"type": "input_image", "image_url": format!("data:image/png;base64,{png_base64}")}
                        ]
                    }
                }),
                json!({
                    "type": "event_msg",
                    "payload": {
                        "type": "item_completed",
                        "item": {
                            "type": "UserMessage",
                            "id": "user-message-1",
                            "content": [
                                {"type": "text", "text": "look at this"},
                                {"type": "local_image", "path": "/var/folders/demo/codex-clipboard-missing.png"}
                            ]
                        }
                    }
                }),
            ],
        );
        let records = vec![SessionRepairRecord {
            id: "session-images".to_string(),
            title: "Local images".to_string(),
            path: session_path.clone(),
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .repair_local_image_attachments(&records, &HashMap::new())
            .expect("repair local images");

        assert_eq!(result.changed_rollout_files, 1);
        assert_eq!(
            result.changed_session_ids,
            HashSet::from(["session-images".to_string()])
        );
        assert_eq!(result.images.recreated, 1);
        assert_eq!(result.images.verified, 1);
        assert_eq!(result.images.invalid, 0);
        assert_eq!(result.backup_dirs.len(), 1);

        let repaired = fs::read_to_string(&session_path).expect("read repaired rollout");
        assert!(repaired.contains(&format!("data:image/png;base64,{png_base64}")));
        let local_path = repaired
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|value| {
                value
                    .pointer("/payload/item/content/1/path")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .expect("rewritten local image path");
        assert!(local_path.starts_with(
            codex
                .path()
                .join("generated_images/session-images")
                .to_string_lossy()
                .as_ref()
        ));
        assert_eq!(
            &fs::read(&local_path).expect("read recovered local image")[..8],
            b"\x89PNG\r\n\x1a\n"
        );

        let second = store
            .repair_local_image_attachments(&records, &HashMap::new())
            .expect("verify repaired local images");
        assert_eq!(second.changed_rollout_files, 0);
        assert_eq!(second.images.recreated, 0);
        assert_eq!(second.images.verified, 1);
        assert!(second.backup_dirs.is_empty());
    }

    #[test]
    fn deep_repair_rewrites_legacy_inline_image_paths_without_item_completed_event() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("sessions dir");
        let session_path = sessions_dir.join("legacy-local-images.jsonl");
        let missing_path = std::env::temp_dir().join("codex-clipboard-legacy-missing.png");
        let missing_path = missing_path.to_string_lossy().to_string();
        let png_base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        write_jsonl(
            &session_path,
            &[
                json!({
                    "type": "session_meta",
                    "payload": {"id": "legacy-session-images", "model_provider": "openai"}
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "id": "legacy-user-message-1",
                        "type": "message",
                        "role": "user",
                        "content": [
                            {
                                "type": "input_text",
                                "text": format!(
                                    "# Files mentioned by the user:\n\n## legacy.png: {missing_path}"
                                )
                            },
                            {
                                "type": "input_text",
                                "text": format!("<image name=[Image #1] path=\"{missing_path}\">")
                            },
                            {
                                "type": "input_image",
                                "image_url": format!("data:image/png;base64,{png_base64}")
                            }
                        ]
                    }
                }),
                json!({
                    "type": "event_msg",
                    "payload": {
                        "type": "user_message",
                        "message": format!(
                            "# Files mentioned by the user:\n\n## legacy.png: {missing_path}"
                        ),
                        "local_images": [missing_path.clone()]
                    }
                }),
            ],
        );
        let records = vec![SessionRepairRecord {
            id: "legacy-session-images".to_string(),
            title: "Legacy local images".to_string(),
            path: session_path.clone(),
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .repair_local_image_attachments(&records, &HashMap::new())
            .expect("repair legacy local images");

        assert_eq!(result.changed_rollout_files, 1);
        assert_eq!(result.images.recreated, 1);
        assert_eq!(result.images.verified, 1);
        assert_eq!(result.images.invalid, 0);
        let repaired = fs::read_to_string(&session_path).expect("read repaired rollout");
        assert!(!repaired.contains(&missing_path));
        let stable_path = codex
            .path()
            .join("generated_images/legacy-session-images/recovered-legacy-user-message-1-0.png");
        assert!(stable_path.is_file());
        assert!(
            repaired
                .matches(stable_path.to_string_lossy().as_ref())
                .count()
                >= 3
        );
        let event = repaired
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|value| {
                value.get("type").and_then(Value::as_str) == Some("event_msg")
                    && value
                        .get("payload")
                        .and_then(|payload| payload.get("type"))
                        .and_then(Value::as_str)
                        == Some("user_message")
            })
            .expect("repaired user event");
        assert_eq!(
            event["payload"]["local_images"][0].as_str(),
            Some(stable_path.to_string_lossy().as_ref())
        );

        let second = store
            .repair_local_image_attachments(&records, &HashMap::new())
            .expect("verify repaired legacy local images");
        assert_eq!(second.changed_rollout_files, 0);
        assert_eq!(second.images.recreated, 0);
        assert_eq!(second.images.verified, 1);
        assert!(second.backup_dirs.is_empty());
    }

    #[test]
    fn deep_repair_finishes_a_partial_inline_image_path_migration() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("sessions dir");
        let session_path = sessions_dir.join("partial-local-images.jsonl");
        let missing_path = std::env::temp_dir().join("codex-clipboard-partial-missing.png");
        let missing_path = missing_path.to_string_lossy().to_string();
        let stable_path = codex
            .path()
            .join("generated_images/partial-session-images/recovered-partial-user-message-0.png");
        let stable_path_text = stable_path.to_string_lossy().to_string();
        let png_base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        write_jsonl(
            &session_path,
            &[
                json!({
                    "type": "session_meta",
                    "payload": {"id": "partial-session-images", "model_provider": "openai"}
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "id": "partial-user-message",
                        "type": "message",
                        "role": "user",
                        "content": [
                            {
                                "type": "input_text",
                                "text": format!(
                                    "# Files mentioned by the user:\n\n## legacy.png: {stable_path_text}"
                                )
                            },
                            {
                                "type": "input_image",
                                "image_url": format!("data:image/png;base64,{png_base64}")
                            }
                        ]
                    }
                }),
                json!({
                    "type": "event_msg",
                    "payload": {
                        "type": "user_message",
                        "message": format!(
                            "# Files mentioned by the user:\n\n## legacy.png: {stable_path_text}"
                        ),
                        "local_images": [missing_path.clone()]
                    }
                }),
            ],
        );
        let records = vec![SessionRepairRecord {
            id: "partial-session-images".to_string(),
            title: "Partial local images".to_string(),
            path: session_path.clone(),
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store
            .repair_local_image_attachments(&records, &HashMap::new())
            .expect("finish partial local image migration");

        assert_eq!(result.changed_rollout_files, 1);
        assert_eq!(result.images.recreated, 1);
        assert!(stable_path.is_file());
        let repaired = fs::read_to_string(&session_path).expect("read repaired rollout");
        assert!(!repaired.contains(&missing_path));
        let event = repaired
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|value| {
                value.get("type").and_then(Value::as_str) == Some("event_msg")
                    && value
                        .get("payload")
                        .and_then(|payload| payload.get("type"))
                        .and_then(Value::as_str)
                        == Some("user_message")
            })
            .expect("repaired user event");
        assert_eq!(
            event["payload"]["local_images"][0].as_str(),
            Some(stable_path_text.as_str())
        );
    }

    #[test]
    fn repair_visibility_rewrites_rollout_session_meta_provider() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-1.jsonl");
        fs::write(
            &session_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"session-1","model_provider":"openai","cwd":"/tmp/demo"}}"#,
                "\n",
                r#"{"message":{"content":[{"text":"hello"}]}}"#,
                "\n"
            ),
        )
        .expect("write session");
        fs::write(
            codex.path().join("config.toml"),
            "model_provider = \"api-key-provider\"\n",
        )
        .expect("write config");
        let store = SessionStore::new(codex.path().to_path_buf());

        let summary = store.repair_visibility().expect("repair");

        assert_eq!(summary.changed_rollout_file_count, 1);
        let content = fs::read_to_string(session_path).expect("read session");
        assert!(content.contains(r#""model_provider":"api-key-provider""#));
        assert!(content.contains(r#""text":"hello""#));
    }

    #[test]
    fn repair_visibility_fills_missing_paginated_rollout_ordinals() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-paginated.jsonl");
        fs::write(
            &session_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"session-paginated","model_provider":"openai","cwd":"/tmp/demo"},"ordinal":0}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"missing ordinal"}]}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_complete"},"ordinal":99}"#,
                "\n"
            ),
        )
        .expect("write paginated session");
        let records = vec![SessionRepairRecord {
            id: "session-paginated".to_string(),
            title: "Paginated".to_string(),
            path: session_path.clone(),
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let (changed, _) = store
            .repair_rollout_visibility("openai", &records, false)
            .expect("repair paginated rollout");

        assert_eq!(changed, 1);
        let ordinals = fs::read_to_string(session_path)
            .expect("read repaired rollout")
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).expect("valid repaired record")
                    ["ordinal"]
                    .as_u64()
                    .expect("repaired record ordinal")
            })
            .collect::<Vec<_>>();
        assert_eq!(ordinals, vec![0, 1, 2]);
    }

    #[test]
    fn repair_visibility_normalizes_rewound_and_repeated_paginated_ordinals() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-rewound.jsonl");
        fs::write(
            &session_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"rewound"},"ordinal":0}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_started"},"ordinal":1}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_complete"},"ordinal":2}"#,
                "\n",
                r#"{"type":"session_meta","payload":{"id":"rewound"},"ordinal":2}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_complete"},"ordinal":10}"#,
                "\n"
            ),
        )
        .expect("write rewound session");
        let records = vec![SessionRepairRecord {
            id: "rewound".to_string(),
            title: "Rewound".to_string(),
            path: session_path.clone(),
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let (changed, _) = store
            .repair_rollout_visibility("openai", &records, false)
            .expect("repair rewound rollout");

        assert_eq!(changed, 1);
        let repaired = fs::read_to_string(session_path).expect("read repaired rollout");
        let records = repaired
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("valid repaired record"))
            .collect::<Vec<_>>();
        // Codex 只认首条 session_meta；恢复会话时误写入的重复 meta 会被丢弃，其余记录连续编号。
        assert_eq!(
            records
                .iter()
                .filter(|value| value["type"] == "session_meta")
                .count(),
            1
        );
        let ordinals = records
            .iter()
            .map(|value| value["ordinal"].as_u64().expect("repaired record ordinal"))
            .collect::<Vec<_>>();
        assert_eq!(ordinals, vec![0, 1, 2, 3]);
    }

    /// fork 出的会话：Codex 从父会话 `end_ordinal_exclusive` 之后接着编号，
    /// 修复不得把它重排回 0，否则投影器报 `expected ordinal N, got 0` 并永久停滞。
    #[test]
    fn repair_visibility_keeps_forked_rollout_ordinals_anchored_to_history_base() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-fork.jsonl");
        fs::write(
            &session_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"fork","history_mode":"paginated","history_base":{"thread_id":"parent","end_byte_offset":4096,"end_ordinal_exclusive":15129}},"ordinal":0}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"},"ordinal":1}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"继续"}]},"ordinal":2}"#,
                "\n",
                r#"{"type":"session_meta","payload":{"id":"fork","history_mode":"paginated","history_base":{"thread_id":"parent","end_byte_offset":4096,"end_ordinal_exclusive":15129}},"ordinal":0}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"},"ordinal":3}"#,
                "\n"
            ),
        )
        .expect("write forked session");
        let records = vec![SessionRepairRecord {
            id: "fork".to_string(),
            title: "Fork".to_string(),
            path: session_path.clone(),
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let (changed, _) = store
            .repair_rollout_visibility("openai", &records, false)
            .expect("repair forked rollout");

        assert_eq!(changed, 1);
        let repaired = fs::read_to_string(&session_path).expect("read repaired rollout");
        let values = repaired
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("valid repaired record"))
            .collect::<Vec<_>>();
        assert_eq!(values.len(), 4);
        assert_eq!(values[0]["type"], "session_meta");
        assert_eq!(
            values[0]["payload"]["history_base"]["end_ordinal_exclusive"],
            15129
        );
        let ordinals = values
            .iter()
            .map(|value| value["ordinal"].as_u64().expect("ordinal"))
            .collect::<Vec<_>>();
        assert_eq!(ordinals, vec![15129, 15130, 15131, 15132]);

        // 已经正确编号的文件不应再次被改写。
        let (second_changed, _) = store
            .repair_rollout_visibility("openai", &records, false)
            .expect("repeat forked repair");
        assert_eq!(second_changed, 0);

        // 投影重建目标与 Codex 的期望保持一致：下一条 ordinal 接着最后一行。
        let target = super::paginated_rollout_projection_target(&session_path)
            .expect("projection target")
            .expect("paginated target");
        assert_eq!(target.next_ordinal, 15133);
        assert_eq!(target.turn_count, 1);
        assert_eq!(
            target.next_byte_offset,
            i64::try_from(fs::metadata(&session_path).expect("metadata").len()).expect("len")
        );
    }

    #[test]
    fn deep_visibility_repair_keeps_forked_context_and_ordinals() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-fork-oversized.jsonl");
        let oversized = "x".repeat(LOCAL_RECOVERY_CONTEXT_TRIGGER_BYTES + 1024);
        fs::write(
            &session_path,
            format!(
                concat!(
                    r#"{{"type":"session_meta","payload":{{"id":"fork","model_provider":"openai","history_mode":"paginated","history_base":{{"thread_id":"parent","end_byte_offset":4096,"end_ordinal_exclusive":40}}}},"ordinal":40}}"#,
                    "\n",
                    r#"{{"type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"问题"}}]}},"ordinal":41}}"#,
                    "\n",
                    r#"{{"type":"response_item","payload":{{"type":"custom_tool_call_output","call_id":"big","output":"{}"}},"ordinal":42}}"#,
                    "\n"
                ),
                oversized
            ),
        )
        .expect("write forked session");
        let records = vec![SessionRepairRecord {
            id: "fork".to_string(),
            title: "Fork".to_string(),
            path: session_path.clone(),
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let original = fs::read(&session_path).unwrap();
        let (changed, _) = store
            .repair_rollout_visibility("openai", &records, true)
            .expect("deep repair forked rollout");

        assert_eq!(changed, 0);
        assert_eq!(fs::read(&session_path).unwrap(), original);
        let repaired = fs::read_to_string(&session_path).expect("read repaired rollout");
        let last = repaired
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).expect("valid record"))
            .expect("last record");
        assert_eq!(last["type"], "response_item");
        assert_eq!(last["ordinal"], 42);
    }

    /// 作为其他会话 fork 来源的祖先，其 `end_byte_offset` 之前的字节被子会话当作不可变历史，
    /// 任何会改动这段前缀的重写都必须跳过，否则子会话的历史会整体失效。
    #[test]
    fn repair_visibility_skips_rewrites_that_would_break_a_fork_ancestor_prefix() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        let archived_dir = codex.path().join("archived_sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        fs::create_dir_all(&archived_dir).expect("archived dir");
        let parent_path = archived_dir.join("rollout-parent.jsonl");
        let parent_content = concat!(
            r#"{"type":"session_meta","payload":{"id":"parent","model_provider":"old-provider"},"ordinal":0}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"},"ordinal":1}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"},"ordinal":2}"#,
            "\n"
        );
        fs::write(&parent_path, parent_content).expect("write parent");
        let child_path = sessions_dir.join("rollout-child.jsonl");
        fs::write(
            &child_path,
            format!(
                concat!(
                    r#"{{"type":"session_meta","payload":{{"id":"child","model_provider":"old-provider","history_mode":"paginated","history_base":{{"thread_id":"parent","end_byte_offset":{},"end_ordinal_exclusive":3}}}},"ordinal":3}}"#,
                    "\n",
                    r#"{{"type":"event_msg","payload":{{"type":"task_started","turn_id":"turn-2"}},"ordinal":4}}"#,
                    "\n"
                ),
                parent_content.len()
            ),
        )
        .expect("write child");
        let store = SessionStore::new(codex.path().to_path_buf());
        let protected = store.protected_rollout_prefixes();
        assert_eq!(
            protected.get("parent").copied(),
            Some(parent_content.len() as u64)
        );

        let records = vec![
            SessionRepairRecord {
                id: "parent".to_string(),
                title: "Parent".to_string(),
                path: parent_path.clone(),
                updated_at: 10,
            },
            SessionRepairRecord {
                id: "child".to_string(),
                title: "Child".to_string(),
                path: child_path.clone(),
                updated_at: 10,
            },
        ];
        let outcome = store
            .repair_rollout_visibility_guarded("new-provider", &records, false, &protected)
            .expect("guarded repair");

        // 子会话可以改写（首行 provider），祖先因为前缀会变动而被跳过并保持原样。
        assert_eq!(outcome.changed, 1);
        assert_eq!(
            outcome.skipped_protected_ancestors,
            vec!["parent".to_string()]
        );
        assert_eq!(
            fs::read_to_string(&parent_path).expect("parent unchanged"),
            parent_content
        );
        assert!(fs::read_to_string(&child_path)
            .expect("child rewritten")
            .contains(r#""model_provider":"new-provider""#));

        // 只在受保护前缀之后追加/改动是允许的：祖先尾部被 Codex 误写入的重复 meta 可以清理。
        let mut appended = parent_content.to_string();
        appended.push_str(
            r#"{"type":"session_meta","payload":{"id":"parent","model_provider":"old-provider"},"ordinal":0}"#,
        );
        appended.push('\n');
        fs::write(&parent_path, &appended).expect("append duplicate meta");
        let outcome = store
            .repair_rollout_visibility_guarded("old-provider", &records[..1], false, &protected)
            .expect("guarded tail repair");
        assert_eq!(outcome.changed, 1);
        assert!(outcome.skipped_protected_ancestors.is_empty());
        assert_eq!(
            fs::read_to_string(&parent_path).expect("parent tail repaired"),
            parent_content
        );
    }

    #[test]
    fn deep_visibility_repair_preserves_model_and_encrypted_items() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("copied-session.jsonl");
        fs::write(
            &session_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"copied","model_provider":"source-provider"},"ordinal":0}"#,
                "\n",
                r#"{"type":"turn_context","payload":{"model":"gpt-5.6-sol"},"ordinal":1}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"保留用户消息"}]},"ordinal":2}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"reasoning","id":"rs_other-instance","encrypted_content":"other-instance-ciphertext"},"ordinal":3}"#,
                "\n",
                r#"{"type":"compacted","payload":{"message":"保留压缩摘要","replacement_history":[{"type":"message","id":"summary-message","role":"user","content":[{"type":"input_text","text":"保留可读历史"}]},{"type":"compaction","id":"cmp_other-instance","encrypted_content":"other-instance-ciphertext"}]},"ordinal":4}"#,
                "\n"
            ),
        )
        .expect("write copied session");
        let records = vec![SessionRepairRecord {
            id: "copied".to_string(),
            title: "Copied".to_string(),
            path: session_path.clone(),
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let (changed, backup_dirs) = store
            .repair_rollout_visibility("openai", &records, true)
            .expect("deep repair copied session");

        assert_eq!(changed, 1);
        assert_eq!(backup_dirs.len(), 1);
        let repaired = fs::read_to_string(&session_path).expect("read repaired session");
        assert!(repaired.contains(r#""model_provider":"openai""#));
        assert!(repaired.contains(r#""model":"gpt-5.6-sol""#));
        assert!(repaired.contains("保留用户消息"));
        assert!(repaired.contains("保留可读历史"));
        assert!(repaired.contains("rs_other-instance"));
        assert!(repaired.contains("cmp_other-instance"));
        assert!(repaired.contains("other-instance-ciphertext"));

        let (second_changed, second_backup_dirs) = store
            .repair_rollout_visibility("openai", &records, true)
            .expect("repeat deep repair");
        assert_eq!(second_changed, 0);
        assert!(second_backup_dirs.is_empty());
    }

    #[test]
    fn deep_visibility_repair_preserves_existing_compaction_and_oversized_history() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("oversized-context.jsonl");
        write_jsonl(
            &session_path,
            &[
                json!({
                    "type": "session_meta",
                    "payload": {"id": "oversized", "model_provider": "openai"}
                }),
                json!({
                    "type": "compacted",
                    "payload": {
                        "message": "保留之前生成的可读摘要",
                        "replacement_history": [{
                            "type": "message",
                            "role": "user",
                            "content": [{"type": "input_text", "text": "早期问题"}]
                        }]
                    }
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "custom_tool_call_output",
                        "call_id": "oversized-output",
                        "output": "x".repeat(LOCAL_RECOVERY_CONTEXT_TRIGGER_BYTES + 1024)
                    }
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "最近问题"}]
                    }
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": "最近回答"}]
                    }
                }),
            ],
        );
        let records = vec![SessionRepairRecord {
            id: "oversized".to_string(),
            title: "Oversized".to_string(),
            path: session_path.clone(),
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let original = fs::read(&session_path).unwrap();
        let (changed, _) = store
            .repair_rollout_visibility("openai", &records, true)
            .expect("repair oversized context");

        assert_eq!(changed, 0);
        assert_eq!(fs::read(&session_path).unwrap(), original);
        let repaired = fs::read_to_string(&session_path).expect("read repaired session");
        let compacted = repaired
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .rfind(|value| value.get("type").and_then(Value::as_str) == Some("compacted"))
            .expect("local recovery compaction");
        assert_eq!(compacted["payload"]["message"], "保留之前生成的可读摘要");
        let replacement_history = compacted["payload"]["replacement_history"]
            .as_array()
            .expect("replacement history");
        assert_eq!(replacement_history.len(), 1);
        let portable_context = compacted["payload"].to_string();
        assert!(portable_context.contains("早期问题"));
        assert!(!portable_context.contains("最近问题"));
        assert!(!portable_context.contains("最近回答"));
        assert!(!portable_context.contains("oversized-output"));

        let (second_changed, second_backups) = store
            .repair_rollout_visibility("openai", &records, true)
            .expect("repeat oversized repair");
        assert_eq!(second_changed, 0);
        assert!(second_backups.is_empty());
    }

    #[test]
    #[ignore = "requires an isolated copy of a local session; never run against the live Codex home"]
    fn visibility_repair_verifies_an_isolated_local_session_copy() {
        let home = std::env::var("CODEX_SWITCHER_REPAIR_FIXTURE_HOME").unwrap();
        let fixture = Path::new(&home).canonicalize().unwrap();
        assert!(fixture.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        assert!(fixture
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("codex-switcher-session-check-"));
        let id = std::env::var("CODEX_SWITCHER_REPAIR_FIXTURE_THREAD").unwrap();
        let store = SessionStore::new(Path::new(&home).to_path_buf());
        let record = store
            .list_sessions(None, None)
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let before = fs::read(&record.path).unwrap();
        let summary = store
            .repair_visibility_with_options(
                Some("deep"),
                Some("openai".into()),
                None,
                None,
                Some(vec![id]),
            )
            .unwrap();
        assert_eq!(summary.reset_history_projection_count, 1);
        assert_eq!(fs::read(&record.path).unwrap(), before);
        assert_eq!(
            store
                .hydrate_missing_history_projections(Some(&[record.id.clone()]))
                .unwrap(),
            1
        );
        let db =
            rusqlite::Connection::open(Path::new(&home).join("thread_history_1.sqlite")).unwrap();
        let items: usize = db
            .query_row(
                "SELECT COUNT(*) FROM thread_items WHERE thread_id=?1",
                rusqlite::params![record.id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            items > 20,
            "native runtime must rebuild the full display index"
        );
        assert!(fs::read(&record.path).unwrap().starts_with(&before));
        println!("isolated fixture: stale projection reset; rollout bytes preserved");
    }

    #[test]
    fn visibility_repair_aborts_before_touching_rollout_when_database_is_invalid() {
        let home = tempdir().unwrap();
        fs::create_dir(home.path().join("sessions")).unwrap();
        let path = home.path().join("sessions/target.jsonl");
        let content = concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"target\",\"model_provider\":\"old\",\"cwd\":\"/tmp/project\"},\"ordinal\":0}\n",
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"keep\"}]},\"ordinal\":1}\n"
        );
        fs::write(&path, content).unwrap();
        fs::write(home.path().join("state_5.sqlite"), b"not a sqlite database").unwrap();
        let store = SessionStore::new(home.path().to_path_buf());
        let result = store.repair_visibility_with_options(
            Some("deep"),
            Some("openai".into()),
            None,
            None,
            Some(vec!["target".into()]),
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), content);
    }

    #[test]
    fn deep_visibility_repair_resets_out_of_bounds_projection_and_keeps_live_context() {
        let home = tempdir().unwrap();
        fs::create_dir(home.path().join("sessions")).unwrap();
        let path = home.path().join("sessions/target.jsonl");
        let values = vec![
            json!({"type":"session_meta","ordinal":0,"payload":{"id":"target","model_provider":"openai","cwd":"/tmp/project","history_mode":"paginated"}}),
            json!({"type":"event_msg","ordinal":1,"payload":{"type":"task_started","turn_id":"turn"}}),
            json!({"type":"turn_context","ordinal":2,"payload":{"model":"gpt-6.1-sol","effort":"high"}}),
            json!({"type":"response_item","ordinal":3,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"question"}]}}),
            json!({"type":"response_item","ordinal":4,"payload":{"type":"reasoning","id":"rs_keep","encrypted_content":"keep-reasoning"}}),
            json!({"type":"compacted","ordinal":5,"payload":{"message":"","replacement_history":[{"type":"compaction","id":"cmp_keep","encrypted_content":"keep-compaction"}]}}),
            json!({"type":"response_item","ordinal":6,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}]}}),
            json!({"type":"event_msg","ordinal":7,"payload":{"type":"task_complete","turn_id":"turn"}}),
        ];
        write_jsonl(&path, &values);
        let original = fs::read(&path).unwrap();
        run_sqlite_test(&home.path().join("state_5.sqlite"), "CREATE TABLE threads (id TEXT PRIMARY KEY,model_provider TEXT,model TEXT,reasoning_effort TEXT,history_mode TEXT); INSERT INTO threads VALUES ('target','openai','gpt-6.1-sol','high','paginated');");
        let history = home.path().join("thread_history_1.sqlite");
        run_sqlite_test(&history, "CREATE TABLE thread_turns (thread_id TEXT,turn_id TEXT); CREATE TABLE thread_items (thread_id TEXT,item_id TEXT); CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY,next_rollout_byte_offset INTEGER,next_rollout_ordinal INTEGER); INSERT INTO thread_turns VALUES ('target','turn'),('other','other-turn'); INSERT INTO thread_items VALUES ('target','stale'),('other','keep'); INSERT INTO thread_history_projection_state VALUES ('target',9999999,688),('other',42,1);");
        let store = SessionStore::new(home.path().to_path_buf());
        let summary = store
            .repair_visibility_with_options(
                Some("deep"),
                Some("openai".into()),
                None,
                None,
                Some(vec!["target".into()]),
            )
            .unwrap();
        assert_eq!(summary.reset_history_projection_count, 1);
        assert!(summary.desktop_reload_required);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(
            run_sqlite_test_output(
                &home.path().join("state_5.sqlite"),
                "SELECT model || '|' || reasoning_effort FROM threads WHERE id='target';"
            )
            .trim(),
            "gpt-6.1-sol|high"
        );
        assert_eq!(
            run_sqlite_test_output(
                &history,
                "SELECT COUNT(*) FROM thread_history_projection_state WHERE thread_id='target';"
            )
            .trim(),
            "0"
        );
        assert_eq!(
            run_sqlite_test_output(
                &history,
                "SELECT COUNT(*) FROM thread_items WHERE thread_id='other';"
            )
            .trim(),
            "1"
        );
    }

    #[test]
    fn targeted_sqlite_repair_forces_only_selected_session_to_gpt_5_5() {
        let codex = tempdir().expect("codex tempdir");
        let db_path = codex.path().join("state_5.sqlite");
        run_sqlite_test(
            &db_path,
            r#"
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    model_provider TEXT,
                    model TEXT,
                    reasoning_effort TEXT
                );
                INSERT INTO threads VALUES ('selected', 'source-provider', 'gpt-5.6-sol', 'high');
                INSERT INTO threads VALUES ('untouched', 'source-provider', 'gpt-5.6-sol', 'high');
            "#,
        );
        let records = vec![SessionRepairRecord {
            id: "selected".to_string(),
            title: "Selected".to_string(),
            path: codex.path().join("selected.jsonl"),
            updated_at: 10,
        }];

        assert_eq!(
            repair_sqlite_db(&db_path, "openai", Some(&records), Some("gpt-5.5"),)
                .expect("repair selected sqlite session"),
            1
        );
        assert_eq!(
            run_sqlite_test_output(
                &db_path,
                "SELECT model_provider || '|' || model || '|' || (reasoning_effort IS NULL) FROM threads WHERE id = 'selected';"
            )
            .trim(),
            "openai|gpt-5.5|1"
        );
        assert_eq!(
            run_sqlite_test_output(
                &db_path,
                "SELECT model_provider || '|' || model || '|' || reasoning_effort FROM threads WHERE id = 'untouched';"
            )
            .trim(),
            "source-provider|gpt-5.6-sol|high"
        );
    }

    #[test]
    fn deep_repair_resets_only_stale_paginated_history_projection() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-stale-projection.jsonl");
        fs::write(
            &session_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"target"},"ordinal":0}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"},"ordinal":1}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"},"ordinal":2}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-2"},"ordinal":3}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-2"},"ordinal":4}"#,
                "\n"
            ),
        )
        .expect("write paginated session");
        let history_db = codex.path().join("thread_history_1.sqlite");
        run_sqlite_test(
            &history_db,
            r#"
                CREATE TABLE thread_items (thread_id TEXT NOT NULL, item_id TEXT NOT NULL);
                CREATE TABLE thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL);
                CREATE TABLE thread_history_projection_state (
                    thread_id TEXT PRIMARY KEY,
                    next_rollout_byte_offset INTEGER NOT NULL,
                    next_rollout_ordinal INTEGER NOT NULL
                );
                INSERT INTO thread_items VALUES ('target', 'old-item'), ('unrelated', 'keep-item');
                INSERT INTO thread_turns VALUES ('target', 'old-turn'), ('unrelated', 'keep-turn');
                INSERT INTO thread_history_projection_state VALUES
                    ('target', 120, 3),
                    ('unrelated', 500, 9);
            "#,
        );
        let records = vec![SessionRepairRecord {
            id: "target".to_string(),
            title: "Target".to_string(),
            path: session_path,
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let (reset, backup_dirs, warnings) = store
            .reset_stale_thread_history_projections(&records, &HashSet::new())
            .expect("reset stale history projection");

        assert_eq!(reset, 1);
        assert_eq!(backup_dirs.len(), 1);
        assert!(warnings.is_empty());
        for table in [
            "thread_items",
            "thread_turns",
            "thread_history_projection_state",
        ] {
            assert_eq!(
                run_sqlite_test_output(
                    &history_db,
                    &format!("SELECT COUNT(*) FROM {table} WHERE thread_id = 'target';")
                )
                .trim(),
                "0"
            );
            assert_eq!(
                run_sqlite_test_output(
                    &history_db,
                    &format!("SELECT COUNT(*) FROM {table} WHERE thread_id = 'unrelated';")
                )
                .trim(),
                "1"
            );
        }
    }

    #[test]
    fn deep_repair_skips_corrupt_paginated_session_and_resets_other_projections() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let valid_path = sessions_dir.join("valid.jsonl");
        fs::write(
            &valid_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"valid"},"ordinal":0}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"},"ordinal":1}"#,
                "\n"
            ),
        )
        .expect("write valid session");
        let corrupt_path = sessions_dir.join("corrupt.jsonl");
        fs::write(
            &corrupt_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"corrupt"},"ordinal":0}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_started","message":"truncated"#,
            ),
        )
        .expect("write corrupt session");
        let history_db = codex.path().join("thread_history_1.sqlite");
        run_sqlite_test(
            &history_db,
            r#"
                CREATE TABLE thread_items (thread_id TEXT NOT NULL, item_id TEXT NOT NULL);
                CREATE TABLE thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL);
                CREATE TABLE thread_history_projection_state (
                    thread_id TEXT PRIMARY KEY,
                    next_rollout_byte_offset INTEGER NOT NULL,
                    next_rollout_ordinal INTEGER NOT NULL
                );
                INSERT INTO thread_items VALUES ('valid', 'old-item'), ('corrupt', 'keep-item');
                INSERT INTO thread_turns VALUES ('valid', 'old-turn'), ('corrupt', 'keep-turn');
                INSERT INTO thread_history_projection_state VALUES
                    ('valid', 1, 1),
                    ('corrupt', 1, 1);
            "#,
        );
        let records = vec![
            SessionRepairRecord {
                id: "valid".to_string(),
                title: "Valid".to_string(),
                path: valid_path,
                updated_at: 10,
            },
            SessionRepairRecord {
                id: "corrupt".to_string(),
                title: "Corrupt".to_string(),
                path: corrupt_path,
                updated_at: 9,
            },
        ];
        let store = SessionStore::new(codex.path().to_path_buf());

        let result = store.reset_stale_thread_history_projections(&records, &HashSet::new());
        assert!(
            result.is_ok(),
            "单个损坏会话不应中断其余会话修复：{result:?}"
        );
        let (reset, _, warnings) = result.expect("best-effort projection reset");
        assert_eq!(reset, 1);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("corrupt"));
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                "SELECT COUNT(*) FROM thread_turns WHERE thread_id = 'valid';"
            )
            .trim(),
            "0"
        );
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                "SELECT COUNT(*) FROM thread_turns WHERE thread_id = 'corrupt';"
            )
            .trim(),
            "1"
        );
    }

    #[test]
    fn history_hydration_skips_reading_healthy_rollout_bodies() {
        let codex = tempdir().unwrap();
        let directory = codex.path().join("sessions");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("healthy.jsonl");
        let mut content = format!(
            "{}\n",
            json!({"type":"session_meta","ordinal":0,"payload":{"id":"healthy"}})
        )
        .into_bytes();
        // A title scan would reach this invalid UTF-8 and fail. Metadata-only
        // lineage construction and the SQL fast path must leave it unread.
        content.extend_from_slice(b"\xff\xfe\n");
        fs::write(&path, content).unwrap();
        let history =
            rusqlite::Connection::open(codex.path().join("thread_history_1.sqlite")).unwrap();
        history.execute_batch("CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER); INSERT INTO thread_history_projection_state VALUES ('healthy', 1, 1);").unwrap();
        let store = SessionStore::new(codex.path().to_path_buf());
        assert_eq!(
            store
                .hydrate_missing_history_projections_with(None, |_, _| {
                    panic!("healthy projections must not invoke native hydration")
                })
                .unwrap(),
            0
        );
    }

    #[test]
    fn history_hydration_only_rebuilds_missing_current_paginated_segments() {
        let codex = tempdir().unwrap();
        let directory = codex.path().join("sessions");
        fs::create_dir_all(&directory).unwrap();
        let parent = directory.join("parent.jsonl");
        write_jsonl(
            &parent,
            &[
                json!({"type":"session_meta","ordinal":0,"payload":{"id":"parent"}}),
                json!({"type":"event_msg","ordinal":1,"payload":{"type":"task_started","turn_id":"parent-turn"}}),
            ],
        );
        write_jsonl(
            &directory.join("child.jsonl"),
            &[
                json!({"type":"session_meta","ordinal":2,"payload":{"id":"child","history_base":{"thread_id":"parent","end_byte_offset":fs::metadata(&parent).unwrap().len(),"end_ordinal_exclusive":2}}}),
            ],
        );
        write_jsonl(
            &directory.join("missing.jsonl"),
            &[json!({"type":"session_meta","ordinal":0,"payload":{"id":"missing"}})],
        );
        write_jsonl(
            &directory.join("legacy.jsonl"),
            &[json!({"type":"session_meta","payload":{"id":"legacy"}})],
        );
        let history =
            rusqlite::Connection::open(codex.path().join("thread_history_1.sqlite")).unwrap();
        history.execute_batch("CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER);").unwrap();
        let store = SessionStore::new(codex.path().to_path_buf());
        let incomplete = store
            .hydrate_missing_history_projections_with(None, |_, ids| {
                assert_eq!(ids, &["child".to_string(), "missing".to_string()]);
                Ok(())
            })
            .unwrap_err();
        assert!(incomplete.contains("未能重建 2 条分页历史"));
        let rebuilt = store
            .hydrate_missing_history_projections_with(None, |_, ids| {
                assert_eq!(ids, &["child".to_string(), "missing".to_string()]);
                for id in ids {
                    history
                        .execute(
                            "INSERT INTO thread_history_projection_state VALUES (?1, 1, 1)",
                            rusqlite::params![id],
                        )
                        .unwrap();
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(rebuilt, 2);
        let rows: usize = history
            .query_row(
                "SELECT COUNT(*) FROM thread_history_projection_state",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            rows, 2,
            "protected ancestors and nonpaginated history stay untouched"
        );
    }

    #[test]
    fn deep_repair_preserves_complete_paginated_history_projection() {
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let session_path = sessions_dir.join("session-complete-projection.jsonl");
        fs::write(
            &session_path,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"target"},"ordinal":0}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"},"ordinal":1}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"},"ordinal":2}"#,
                "\n"
            ),
        )
        .expect("write paginated session");
        let file_size = fs::metadata(&session_path).expect("session metadata").len();
        let history_db = codex.path().join("thread_history_1.sqlite");
        run_sqlite_test(
            &history_db,
            &format!(
                r#"
                    CREATE TABLE thread_items (thread_id TEXT NOT NULL, item_id TEXT NOT NULL);
                    CREATE TABLE thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL);
                    CREATE TABLE thread_history_projection_state (
                        thread_id TEXT PRIMARY KEY,
                        next_rollout_byte_offset INTEGER NOT NULL,
                        next_rollout_ordinal INTEGER NOT NULL
                    );
                    INSERT INTO thread_items VALUES ('target', 'item');
                    INSERT INTO thread_turns VALUES ('target', 'turn-1');
                    INSERT INTO thread_history_projection_state VALUES ('target', {file_size}, 3);
                "#
            ),
        );
        let records = vec![SessionRepairRecord {
            id: "target".to_string(),
            title: "Target".to_string(),
            path: session_path,
            updated_at: 10,
        }];
        let store = SessionStore::new(codex.path().to_path_buf());

        let (reset, backup_dirs, warnings) = store
            .reset_stale_thread_history_projections(&records, &HashSet::new())
            .expect("preserve complete history projection");

        assert_eq!(reset, 0);
        assert!(backup_dirs.is_empty());
        assert!(warnings.is_empty());
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                "SELECT COUNT(*) FROM thread_turns WHERE thread_id = 'target';"
            )
            .trim(),
            "1"
        );

        let (forced_reset, forced_backup_dirs, warnings) = store
            .reset_stale_thread_history_projections(
                &records,
                &HashSet::from(["target".to_string()]),
            )
            .expect("force reset changed image projection");
        assert_eq!(forced_reset, 1);
        assert_eq!(forced_backup_dirs.len(), 1);
        assert!(warnings.is_empty());
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                "SELECT COUNT(*) FROM thread_turns WHERE thread_id = 'target';"
            )
            .trim(),
            "0"
        );
    }

    /// Codex 0.154 会把同一线程续写到 `..._<段 id>.jsonl`：列表要按线程归并，
    /// 内容要拼接各段，投影要按物理段分别校对（首段只到 history_base 边界）。
    #[test]
    fn split_lineage_is_listed_once_and_projection_is_reset_per_physical_segment() {
        const LOGICAL: &str = "01a06a6e-489b-7953-b7a2-46c08f772a12";
        const SEGMENT: &str = "01a09f06-f038-70e1-8cfc-ba9feba3c47e";
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions").join("2026").join("09");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let line = |ordinal: u64, body: &str| format!("{{\"ordinal\":{ordinal},{body}}}\n");
        let first_lines = [
            line(
                0,
                &format!(r#""type":"session_meta","payload":{{"id":"{LOGICAL}","cwd":"/work"}}"#),
            ),
            line(
                1,
                r#""type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"首段标题"}]}"#,
            ),
            line(
                2,
                r#""type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}"#,
            ),
            // 边界之外：Codex 已经把这个失败的轮次丢弃，续写段从 ordinal 3 重新开始。
            line(
                3,
                r#""type":"event_msg","payload":{"type":"task_started","turn_id":"beyond-cutoff-marker"}"#,
            ),
        ];
        let cutoff = first_lines[..3].iter().map(String::len).sum::<usize>() as u64;
        let first_path = sessions_dir.join(format!("rollout-2026-09-04T11-20-07-{LOGICAL}.jsonl"));
        fs::write(&first_path, first_lines.concat()).expect("write first segment");
        let second_lines = [
            line(
                3,
                &format!(
                    r#""type":"session_meta","payload":{{"id":"{LOGICAL}","cwd":"/work","history_base":{{"thread_id":"{LOGICAL}","end_byte_offset":{cutoff},"end_ordinal_exclusive":3}}}}"#
                ),
            ),
            line(
                4,
                r#""type":"event_msg","payload":{"type":"task_started","turn_id":"second-segment-marker"}"#,
            ),
        ];
        let second_path = sessions_dir.join(format!(
            "rollout-2026-09-14T16-27-07-{LOGICAL}_{SEGMENT}.jsonl"
        ));
        fs::write(&second_path, second_lines.concat()).expect("write second segment");
        let first_len = fs::metadata(&first_path).unwrap().len();
        let second_len = fs::metadata(&second_path).unwrap().len();

        let store = SessionStore::new(codex.path().to_path_buf());
        let sessions = store.list_sessions(None, None).expect("list sessions");
        assert_eq!(sessions.len(), 1, "同一线程的多段文件只能列出一条会话");
        let record = &sessions[0];
        assert_eq!(record.id, LOGICAL);
        assert_eq!(record.title, "首段标题");
        assert_eq!(record.path, second_path.to_string_lossy());
        assert_eq!(record.size_bytes, cutoff + second_len);

        // 内容搜索覆盖续写段，但不包含首段边界之外被丢弃的记录。
        assert_eq!(
            store
                .list_sessions(None, Some("second-segment-marker".to_string()))
                .unwrap()
                .len(),
            1
        );
        assert!(store
            .list_sessions(None, Some("beyond-cutoff-marker".to_string()))
            .unwrap()
            .is_empty());
        let read_path = store.find_session_read_path(LOGICAL).expect("read path");
        assert_ne!(read_path, first_path);
        assert_ne!(read_path, second_path);
        let merged = fs::read_to_string(&read_path).unwrap();
        assert_eq!(merged.lines().count(), 5);
        // 写操作仍然落在当前写入段。
        assert_eq!(store.find_session_path(LOGICAL).unwrap(), second_path);

        // 首段在切段前已被 Codex 投影到文件末尾（含边界外的轮次），这是正常状态；
        // 续写段的投影过期（少一条 ordinal），只应重置续写段。
        let history_db = codex.path().join("thread_history_1.sqlite");
        run_sqlite_test(
            &history_db,
            &format!(
                r#"
                    CREATE TABLE thread_items (thread_id TEXT NOT NULL, item_id TEXT NOT NULL);
                    CREATE TABLE thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL);
                    CREATE TABLE thread_history_projection_state (
                        thread_id TEXT PRIMARY KEY,
                        next_rollout_byte_offset INTEGER NOT NULL,
                        next_rollout_ordinal INTEGER NOT NULL
                    );
                    INSERT INTO thread_turns VALUES ('{LOGICAL}', 'turn-1'), ('{LOGICAL}', 'beyond-cutoff-marker'), ('{SEGMENT}', 'second-segment-marker');
                    INSERT INTO thread_history_projection_state VALUES
                        ('{LOGICAL}', {first_len}, 4),
                        ('{SEGMENT}', {second_len}, 4);
                "#
            ),
        );
        let records = vec![SessionRepairRecord {
            id: LOGICAL.to_string(),
            title: "首段标题".to_string(),
            path: second_path.clone(),
            updated_at: 10,
        }];
        let (reset, backup_dirs, warnings) = store
            .reset_stale_thread_history_projections(&records, &HashSet::new())
            .expect("reset lineage projection");
        assert_eq!(reset, 1, "只重置当前写入段，被引用的首段保持不动");
        assert_eq!(backup_dirs.len(), 1);
        assert!(warnings.is_empty());
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                &format!("SELECT COUNT(*) FROM thread_turns WHERE thread_id = '{LOGICAL}';")
            )
            .trim(),
            "2"
        );
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                &format!("SELECT COUNT(*) FROM thread_turns WHERE thread_id = '{SEGMENT}';")
            )
            .trim(),
            "0"
        );

        // 续写段投影完整后不再重置。
        run_sqlite_test(
            &history_db,
            &format!(
                "INSERT INTO thread_turns VALUES ('{SEGMENT}', 'second-segment-marker'); INSERT INTO thread_history_projection_state VALUES ('{SEGMENT}', {second_len}, 5);"
            ),
        );
        let (reset_again, _, warnings) = store
            .reset_stale_thread_history_projections(&records, &HashSet::new())
            .expect("recheck lineage projection");
        assert_eq!(reset_again, 0);
        assert!(warnings.is_empty());

        // 强制重置（例如文件被改写）时也只重建当前写入段。
        let (forced, _, warnings) = store
            .reset_stale_thread_history_projections(&records, &HashSet::from([LOGICAL.to_string()]))
            .expect("force reset lineage projection");
        assert_eq!(forced, 1);
        assert!(warnings.is_empty());
        assert_eq!(
            run_sqlite_test_output(
                &history_db,
                &format!("SELECT COUNT(*) FROM thread_turns WHERE thread_id = '{LOGICAL}';")
            )
            .trim(),
            "2"
        );
    }

    /// 切号会话修复会改写所有 rollout；被续写段引用的前缀必须逐字节保留。
    #[test]
    fn model_compatibility_rewrite_keeps_protected_prefix_untouched() {
        const LOGICAL: &str = "01a06a6e-489b-7953-b7a2-46c08f772a12";
        const SEGMENT: &str = "01a09f06-f038-70e1-8cfc-ba9feba3c47e";
        let codex = tempdir().expect("codex tempdir");
        let sessions_dir = codex.path().join("sessions");
        fs::create_dir_all(&sessions_dir).expect("session dir");
        let line = |ordinal: u64, body: &str| format!("{{\"ordinal\":{ordinal},{body}}}\n");
        let protected_lines = [
            line(
                0,
                &format!(
                    r#""type":"session_meta","payload":{{"id":"{LOGICAL}","model_provider":"old-provider"}}"#
                ),
            ),
            line(
                1,
                r#""type":"turn_context","payload":{"model":"Zc/qwen3.8-max","turn_id":"turn-1"}"#,
            ),
        ];
        let cutoff = protected_lines.iter().map(String::len).sum::<usize>() as u64;
        let tail_line = line(
            2,
            r#""type":"turn_context","payload":{"model":"Zc/qwen3.8-max","turn_id":"turn-2"}"#,
        );
        let first_path = sessions_dir.join(format!("rollout-2026-09-04T11-20-07-{LOGICAL}.jsonl"));
        fs::write(
            &first_path,
            format!("{}{tail_line}", protected_lines.concat()),
        )
        .expect("write first segment");
        let second_path = sessions_dir.join(format!(
            "rollout-2026-09-14T16-27-07-{LOGICAL}_{SEGMENT}.jsonl"
        ));
        fs::write(
            &second_path,
            line(
                2,
                &format!(
                    r#""type":"session_meta","payload":{{"id":"{LOGICAL}","model_provider":"old-provider","history_base":{{"thread_id":"{LOGICAL}","end_byte_offset":{cutoff},"end_ordinal_exclusive":2}}}}"#
                ),
            ),
        )
        .expect("write second segment");

        let store = SessionStore::new(codex.path().to_path_buf());
        store
            .repair_model_compatibility("openai")
            .expect("repair model compatibility");

        let first = fs::read_to_string(&first_path).unwrap();
        assert!(
            first.starts_with(&protected_lines.concat()),
            "受保护前缀必须逐字节保留:\n{first}"
        );
        let rewritten_tail = first[protected_lines.concat().len()..].to_string();
        assert!(
            !rewritten_tail.contains("Zc/qwen3.8-max"),
            "边界之后的记录仍要修复:\n{rewritten_tail}"
        );
        let second = fs::read_to_string(&second_path).unwrap();
        assert!(second.contains(r#""model_provider":"openai""#));
        assert!(second.contains(&format!(r#""end_byte_offset":{cutoff}"#)));
    }

    #[test]
    fn sqlite_backup_scope_deduplicates_backups_and_skips_unchanged_visibility_writes() {
        let home = tempfile::tempdir().expect("tempdir");
        let state_db = home.path().join("state_5.sqlite");
        let history_db = home.path().join("thread_history_1.sqlite");
        let sessions_dir = home.path().join("sessions/2026/04/20");
        fs::create_dir_all(&sessions_dir).expect("create sessions dir");
        let rollout = sessions_dir.join("rollout-2026-04-20T10-00-00-019cf7ad-eb95-7e92-a84f-aa1111111111.jsonl");
        fs::write(
            &rollout,
            concat!(
                r#"{"timestamp":"2026-04-20T10:00:00Z","type":"session_meta","payload":{"id":"019cf7ad-eb95-7e92-a84f-aa1111111111","cwd":"/repo","source":"vscode","model_provider":"openai"}}"#,
                "\n",
                r#"{"timestamp":"2026-04-20T10:00:01Z","type":"event_msg","payload":{"type":"user_message","message":"hello"}}"#,
                "\n"
            ),
        )
        .expect("write rollout");

        {
            let conn = super::Connection::open(&state_db).expect("open state db");
            conn.execute_batch(
                "CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    title TEXT,
                    first_user_message TEXT,
                    preview TEXT,
                    model_provider TEXT,
                    has_user_event INTEGER,
                    thread_source TEXT,
                    archived INTEGER,
                    archived_at INTEGER
                );
                INSERT INTO threads VALUES (
                    '019cf7ad-eb95-7e92-a84f-aa1111111111',
                    'hello',
                    'hello',
                    'hello',
                    'openai',
                    1,
                    'user',
                    0,
                    NULL
                );",
            )
            .expect("init state db");
        }
        {
            let conn = super::Connection::open(&history_db).expect("open history db");
            conn.execute_batch("CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT);")
                .expect("init history db");
        }

        let record = SessionRepairRecord {
            id: "019cf7ad-eb95-7e92-a84f-aa1111111111".to_string(),
            title: "hello".to_string(),
            path: rollout,
            updated_at: 1_700_000_000,
        };
        let (changed, backup_dir) = super::repair_sqlite_db_with_options(
            &state_db,
            "openai",
            Some(std::slice::from_ref(&record)),
            None,
            None,
            true,
        )
        .expect("check unchanged sqlite db");
        assert_eq!(changed, 0);
        assert!(
            backup_dir.is_none(),
            "unchanged SQLite visibility check must not copy backup files"
        );

        let first_dir = {
            let _scope = super::SqliteBackupScope::enter();
            let first = super::backup_sqlite_file(&history_db).expect("first backup");
            let second = super::backup_sqlite_file(&history_db).expect("second backup in same scope");
            assert_eq!(
                first, second,
                "active SqliteBackupScope must copy each DB at most once"
            );
            assert!(Path::new(&first).join("thread_history_1.sqlite").exists());
            first
        };
        std::thread::sleep(std::time::Duration::from_millis(2));
        let outside_dir = super::backup_sqlite_file(&history_db).expect("backup after scope drop");
        assert_ne!(
            first_dir, outside_dir,
            "dropping SqliteBackupScope must clear cached backup paths"
        );
    }

    #[test]
    fn preserve_file_mtime_restores_reference_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let reference = dir.path().join("reference.jsonl");
        let target = dir.path().join("target.jsonl");
        fs::write(&reference, "before\n").expect("write reference");
        let expected = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_123);
        fs::OpenOptions::new()
            .write(true)
            .open(&reference)
            .expect("open reference")
            .set_modified(expected)
            .expect("set reference mtime");
        let expected_readback = fs::metadata(&reference)
            .expect("stat reference")
            .modified()
            .expect("reference mtime");

        fs::write(&target, "rewritten\n").expect("write target");
        super::preserve_file_mtime(&reference, &target);
        let actual = fs::metadata(&target)
            .expect("stat target")
            .modified()
            .expect("target mtime");
        assert_eq!(actual, expected_readback);
    }

    fn run_sqlite_test(db_path: &std::path::Path, sql: &str) {
        let output = system_command::new("sqlite3")
            .arg(db_path)
            .arg(sql)
            .output()
            .expect("run sqlite3");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn run_sqlite_test_output(db_path: &std::path::Path, sql: &str) -> String {
        let output = system_command::new("sqlite3")
            .arg(db_path)
            .arg(sql)
            .output()
            .expect("run sqlite3");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }
}
