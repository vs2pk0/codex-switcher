mod account;
mod acp;
mod extensions;
mod api_model_catalog;
mod api_model_settings;
mod api_service;
mod app_time;
mod app_update;
mod export_file;
mod external_url;
mod instances;
mod oauth;
mod opencodex;
mod pricing_sync;
mod push;
mod quota_list;
mod reset;
mod service_binding;
mod session;
mod subscription;
mod system_command;
mod token_keeper;
mod usage;
mod usage_timing;

use account::{
    write_bytes_atomic, write_reader_atomic, AccountStore, ApiKeyAccountBindingInput,
    ApiKeyAccountUpdateInput, CodexAccount, CodexQuota, CodexResetCredit,
};
use oauth::CodexOAuthLoginStartResponse;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use session::{
    CodexSessionAsset, CodexSessionContentPage, CodexSessionMessageMutationResult,
    CodexSessionModelCompatibilityRepairSummary, CodexSessionMutationResult, CodexSessionRecord,
    CodexSessionTokenStats, CodexSessionTrashSummary, CodexSessionTurnMutationResult,
    CodexSessionVisibilityRepairInstanceList, CodexSessionVisibilityRepairInstanceOption,
    CodexSessionVisibilityRepairProviderList, CodexSessionVisibilityRepairSummary,
    CodexTrashedSessionRecord, SessionStore,
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "macos"))]
use std::process::Command;
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    Arc, Mutex, MutexGuard, OnceLock,
};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tempfile::TempDir;
use usage::{CodexUsageActivity, CodexUsageDashboard, CodexUsagePricing, CodexUsagePricingConfig};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexOAuthCallbackEvent {
    login_id: String,
    ok: bool,
    message: String,
}

static OAUTH_CALLBACK_LISTENER_GENERATION: AtomicU64 = AtomicU64::new(0);
static OAUTH_ACTIVE_LISTENER: OnceLock<Mutex<Option<(u64, String)>>> = OnceLock::new();
const OAUTH_BROWSER_START_PREFIX: &str = "/auth/start/";
const MAX_OAUTH_CONCURRENT_CONNECTIONS: usize = 16;
const MAX_OAUTH_HEADER_BYTES: usize = 64 * 1024;
const OAUTH_SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CodexApiKeyModel {
    pub(crate) id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) owned_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) input_modalities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning: Option<api_model_catalog::ApiModelReasoning>,
}

const MAX_API_MODEL_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_API_MODELS: usize = 500;
const MAX_API_MODEL_ID_CHARS: usize = 256;
const MAX_API_BALANCE_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct CodexApiKeyBalance {
    provider: String,
    balance_kind: String,
    available_amount: Option<f64>,
    used_amount: Option<f64>,
    total_amount: Option<f64>,
    currency: String,
    unlimited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan_name: Option<String>,
}

#[derive(Debug, Clone)]
struct CodexRelayBalanceEndpoints {
    new_api_status: reqwest::Url,
    new_api_usage: reqwest::Url,
    new_api_billing_subscription: reqwest::Url,
    new_api_billing_usage: reqwest::Url,
    sub2api_usage: reqwest::Url,
    insecure_http_origin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexSwitcherSettings {
    #[serde(default)]
    api_model_settings: api_model_settings::ApiModelSettings,
    #[serde(default)]
    reset_config_on_account_switch: bool,
    #[serde(default)]
    repair_sessions_on_account_switch: bool,
    #[serde(default = "default_monitor_quota")]
    monitor_quota: bool,
    quota_refresh_minutes: u64,
    current_account_refresh_minutes: u64,
    #[serde(default)]
    quota_next_refresh_at: u64,
    #[serde(default)]
    current_account_next_refresh_at: u64,
    sort_mode: String,
    #[serde(default = "default_sort_direction")]
    sort_direction: String,
    custom_order: Vec<String>,
    #[serde(default)]
    pinned_account_ids: Vec<String>,
    #[serde(default = "default_account_type_filter")]
    account_type_filter: String,
    #[serde(default = "default_page_size")]
    page_size: u64,
    #[serde(default = "default_account_view_mode")]
    account_view_mode: String,
    #[serde(default = "default_sidebar_enabled")]
    sidebar_enabled: bool,
    #[serde(default)]
    acp_menu_enabled: bool,
    #[serde(default)]
    plugin_management_unlocked: bool,
    #[serde(default)]
    plugin_management_enabled: bool,
    #[serde(default = "default_show_quota_countdowns")]
    show_quota_countdowns: bool,
    #[serde(default = "default_show_additional_quota_windows")]
    show_additional_quota_windows: bool,
    #[serde(default = "default_token_keeper_enabled")]
    token_keeper_enabled: bool,
    #[serde(default = "default_badge_style")]
    badge_style: String,
    #[serde(default = "default_badge_styles")]
    badge_styles: HashMap<String, String>,
    #[serde(default = "default_max_columns")]
    max_columns: u64,
    #[serde(default = "default_language")]
    language: String,
    #[serde(default = "default_time_zone")]
    time_zone: String,
}

const MAX_REFRESH_MINUTES: u64 = 518400;
static SWITCHER_SETTINGS_LOCK: Mutex<()> = Mutex::new(());

impl Default for CodexSwitcherSettings {
    fn default() -> Self {
        Self {
            api_model_settings: api_model_settings::ApiModelSettings::default(),
            reset_config_on_account_switch: false,
            repair_sessions_on_account_switch: false,
            monitor_quota: true,
            quota_refresh_minutes: 10,
            current_account_refresh_minutes: 10,
            quota_next_refresh_at: 0,
            current_account_next_refresh_at: 0,
            sort_mode: "created_at".to_string(),
            sort_direction: default_sort_direction(),
            custom_order: Vec::new(),
            pinned_account_ids: Vec::new(),
            account_type_filter: default_account_type_filter(),
            page_size: default_page_size(),
            account_view_mode: default_account_view_mode(),
            sidebar_enabled: default_sidebar_enabled(),
            acp_menu_enabled: false,
            plugin_management_unlocked: false,
            plugin_management_enabled: false,
            show_quota_countdowns: default_show_quota_countdowns(),
            show_additional_quota_windows: default_show_additional_quota_windows(),
            token_keeper_enabled: default_token_keeper_enabled(),
            badge_style: default_badge_style(),
            badge_styles: default_badge_styles(),
            max_columns: default_max_columns(),
            language: default_language(),
            time_zone: default_time_zone(),
        }
    }
}

impl CodexSwitcherSettings {
    fn normalized(mut self) -> Self {
        self.monitor_quota = true;
        self.quota_refresh_minutes = clamp_refresh_minutes(self.quota_refresh_minutes);
        self.current_account_refresh_minutes =
            clamp_refresh_minutes(self.current_account_refresh_minutes);
        self.quota_next_refresh_at =
            normalize_next_refresh_at(self.quota_next_refresh_at, self.quota_refresh_minutes);
        self.current_account_next_refresh_at = normalize_next_refresh_at(
            self.current_account_next_refresh_at,
            self.current_account_refresh_minutes,
        );
        self.account_view_mode = normalize_account_view_mode(&self.account_view_mode);
        self.language = normalize_language(&self.language);
        self.time_zone = app_time::normalize_time_zone(&self.time_zone);
        self.plugin_management_enabled &= self.plugin_management_unlocked;
        self
    }
}

fn default_time_zone() -> String {
    app_time::SYSTEM_TIME_ZONE.to_string()
}

fn default_monitor_quota() -> bool {
    true
}

fn clamp_refresh_minutes(value: u64) -> u64 {
    value.clamp(1, MAX_REFRESH_MINUTES)
}

fn normalize_next_refresh_at(value: u64, interval_minutes: u64) -> u64 {
    if value == 0 {
        return 0;
    }
    let Ok(now_ms) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return 0;
    };
    let now = now_ms.as_millis() as u64;
    let interval_ms = clamp_refresh_minutes(interval_minutes) * 60_000;
    if value > now && value - now <= interval_ms {
        value
    } else {
        0
    }
}

fn default_badge_style() -> String {
    "classic".to_string()
}

fn default_sort_direction() -> String {
    "desc".to_string()
}

fn default_account_type_filter() -> String {
    "all".to_string()
}

fn default_page_size() -> u64 {
    50
}

fn default_account_view_mode() -> String {
    "card".to_string()
}

fn default_sidebar_enabled() -> bool {
    true
}

fn normalize_account_view_mode(value: &str) -> String {
    match value {
        "compact" | "table" => value.to_string(),
        _ => default_account_view_mode(),
    }
}

fn default_show_quota_countdowns() -> bool {
    true
}

fn default_show_additional_quota_windows() -> bool {
    true
}

fn default_token_keeper_enabled() -> bool {
    true
}

fn default_badge_styles() -> HashMap<String, String> {
    HashMap::from([
        ("free".to_string(), "gold".to_string()),
        ("plus".to_string(), "amber".to_string()),
        ("proLite".to_string(), "violet".to_string()),
        ("proMax".to_string(), "cyan".to_string()),
        ("team".to_string(), "emerald".to_string()),
        ("api".to_string(), "stamp".to_string()),
    ])
}

fn default_max_columns() -> u64 {
    // 0 表示前端按窗口宽度自适应计算每行账号数。
    0
}

fn default_language() -> String {
    "zh-CN".to_string()
}

fn normalize_language(value: &str) -> String {
    match value {
        "zh-TW" | "en" | "ru" => value.to_string(),
        _ => default_language(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexSwitcherPaths {
    app_dir: String,
    accounts_json: String,
    settings_json: String,
    backup_dir: String,
    account_dir: String,
    session_dir: String,
    statistics_dir: String,
    data_dir: String,
    codex_home: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct CodexConfigFileContent {
    kind: String,
    name: String,
    path: String,
    content: String,
    exists: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexConfigFileKind {
    AuthJson,
    ConfigToml,
}

impl CodexConfigFileKind {
    fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auth" | "auth.json" => Ok(Self::AuthJson),
            "config" | "config.toml" => Ok(Self::ConfigToml),
            _ => Err("只允许编辑 auth.json 或 config.toml".to_string()),
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::AuthJson => "auth",
            Self::ConfigToml => "config",
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Self::AuthJson => "auth.json",
            Self::ConfigToml => "config.toml",
        }
    }

    fn default_content(self) -> &'static str {
        match self {
            Self::AuthJson => "{}\n",
            Self::ConfigToml => "",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexSwitcherBackupFile {
    name: String,
    path: String,
    created_at: String,
    size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_instance_name: Option<String>,
    manual: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexSwitcherBackupProgressEvent {
    task_id: String,
    status: String,
    progress: u8,
    message: String,
    backup_file: Option<CodexSwitcherBackupFile>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexSessionRestoreResult {
    restored: bool,
    visibility_repaired: bool,
    visibility: Option<CodexSessionVisibilityRepairSummary>,
    warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CodexAccountSwitchResult {
    pub(crate) account: CodexAccount,
    pub(crate) synchronized_session_provider_count: usize,
    pub(crate) warning: Option<String>,
}

#[tauri::command]
fn list_codex_accounts() -> Result<Vec<CodexAccount>, String> {
    AccountStore::default().list_accounts()
}

#[tauri::command]
fn get_current_codex_account() -> Result<Option<CodexAccount>, String> {
    AccountStore::default().current_account()
}

#[tauri::command]
fn detect_current_codex_account() -> Result<Option<CodexAccount>, String> {
    AccountStore::default().detect_current_account_from_codex_config()
}

#[tauri::command]
fn import_codex_from_json(json_content: String) -> Result<Vec<CodexAccount>, String> {
    AccountStore::default().import_from_json(&json_content)
}

#[tauri::command]
fn import_codex_from_local() -> Result<Vec<CodexAccount>, String> {
    AccountStore::default().import_from_local()
}

#[tauri::command]
fn add_codex_account_with_api_key(
    api_key: String,
    api_base_url: Option<String>,
    api_provider_name: Option<String>,
    api_official_url: Option<String>,
    account_name: Option<String>,
    bound_oauth_account_id: Option<String>,
    bound_oauth_use_local_gateway: Option<bool>,
) -> Result<CodexAccount, String> {
    AccountStore::default().add_api_key_account_with_binding(ApiKeyAccountBindingInput {
        api_key,
        api_base_url,
        api_provider_name,
        api_official_url,
        account_name,
        bound_oauth_account_id,
        bound_oauth_use_local_gateway: bound_oauth_use_local_gateway.unwrap_or(false),
    })
}

#[tauri::command]
fn update_codex_api_key_credentials(
    input: ApiKeyAccountUpdateInput,
) -> Result<CodexAccount, String> {
    AccountStore::default().update_api_key_credentials(input)
}

fn codex_models_endpoint(base_url: Option<&str>) -> Result<String, String> {
    let base_url = base_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("https://api.openai.com/v1");
    let mut url =
        reqwest::Url::parse(base_url).map_err(|error| format!("Base URL 无效: {}", error))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("Base URL 必须是有效的 http:// 或 https:// 地址".to_string());
    }
    let path = url.path().trim_end_matches('/');
    if !path.ends_with("/models") {
        let models_path = if path.is_empty() {
            "/models".to_string()
        } else {
            format!("{}/models", path)
        };
        url.set_path(&models_path);
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

fn parse_codex_api_key_models(body: &str) -> Result<Vec<CodexApiKeyModel>, String> {
    let payload = serde_json::from_str::<Value>(body)
        .map_err(|error| format!("解析模型列表 JSON 失败: {}", error))?;
    let items = payload
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| payload.get("models").and_then(Value::as_array))
        .or_else(|| payload.as_array())
        .ok_or_else(|| "模型列表响应中缺少 data 或 models 数组".to_string())?;

    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for item in items {
        let Some(id) = (match item {
            Value::String(id) => Some(id.as_str()),
            Value::Object(fields) => fields
                .get("id")
                .or_else(|| fields.get("model"))
                .or_else(|| fields.get("name"))
                .and_then(Value::as_str),
            _ => None,
        })
        .map(str::trim) else {
            continue;
        };
        if id.is_empty()
            || id.chars().count() > MAX_API_MODEL_ID_CHARS
            || id.chars().any(char::is_control)
            || !seen.insert(id.to_ascii_lowercase())
        {
            continue;
        }
        let owned_by = item.as_object().and_then(|fields| {
            fields
                .get("owned_by")
                .or_else(|| fields.get("ownedBy"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .filter(|value| {
                    value.chars().count() <= MAX_API_MODEL_ID_CHARS
                        && !value.chars().any(char::is_control)
                })
                .map(ToOwned::to_owned)
        });
        models.push(CodexApiKeyModel {
            id: id.to_string(),
            owned_by,
            input_modalities: api_model_catalog::parse_input_modalities(item),
            reasoning: api_model_catalog::parse_reasoning(item),
        });
        if models.len() >= MAX_API_MODELS {
            break;
        }
    }
    models.sort_by(|left, right| {
        left.id
            .to_ascii_lowercase()
            .cmp(&right.id.to_ascii_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(models)
}

#[tauri::command]
async fn fetch_codex_api_key_models(account_id: String) -> Result<Vec<CodexApiKeyModel>, String> {
    let account = AccountStore::default()
        .list_accounts()?
        .into_iter()
        .find(|account| account.id == account_id)
        .ok_or_else(|| "账号不存在".to_string())?;
    fetch_codex_api_key_models_for_account(&account).await
}

pub(crate) async fn fetch_codex_api_key_models_for_account(
    account: &CodexAccount,
) -> Result<Vec<CodexApiKeyModel>, String> {
    if account.auth_mode.as_deref() != Some("apikey") {
        return Err("只有 API Key 账号可以获取模型列表".to_string());
    }
    let api_key = account
        .openai_api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "API Key 账号缺少 OPENAI_API_KEY".to_string())?;
    let endpoint = codex_models_endpoint(account.api_base_url.as_deref())?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| format!("创建模型列表请求失败: {}", error))?;
    let mut response = client
        .get(&endpoint)
        .bearer_auth(api_key)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| format!("请求模型列表失败: {}", error))?;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_API_MODEL_RESPONSE_BYTES as u64)
    {
        return Err(format!(
            "模型列表响应超过 {} MiB 限制",
            MAX_API_MODEL_RESPONSE_BYTES / 1024 / 1024
        ));
    }
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("读取模型列表响应失败: {}", error))?
    {
        if body.len() + chunk.len() > MAX_API_MODEL_RESPONSE_BYTES {
            return Err(format!(
                "模型列表响应超过 {} MiB 限制",
                MAX_API_MODEL_RESPONSE_BYTES / 1024 / 1024
            ));
        }
        body.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&body).into_owned();
    if !status.is_success() {
        return Err(format!(
            "模型列表接口返回 {}: {}",
            status,
            compact_http_body(&body)
        ));
    }
    parse_codex_api_key_models(&body)
}

fn relay_balance_url(root: &reqwest::Url, suffix: &str) -> reqwest::Url {
    let mut url = root.clone();
    let root_path = root.path().trim_end_matches('/');
    let suffix = suffix.trim_start_matches('/');
    let path = if root_path.is_empty() {
        format!("/{}", suffix)
    } else {
        format!("{}/{}", root_path, suffix)
    };
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    url
}

fn codex_relay_balance_endpoints(
    base_url: Option<&str>,
) -> Result<CodexRelayBalanceEndpoints, String> {
    let base_url = base_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "API Key 账号未设置 Base URL，无法查询中转站余额".to_string())?;
    let mut root =
        reqwest::Url::parse(base_url).map_err(|error| format!("Base URL 无效: {}", error))?;
    if !matches!(root.scheme(), "http" | "https") || root.host_str().is_none() {
        return Err("Base URL 必须是有效的 http:// 或 https:// 地址".to_string());
    }
    let mut root_path = root.path().trim_end_matches('/').to_string();
    if root_path == "/v1" {
        root_path.clear();
    } else if let Some(prefix) = root_path.strip_suffix("/v1") {
        root_path = prefix.to_string();
    }
    root.set_path(if root_path.is_empty() {
        "/"
    } else {
        &root_path
    });
    root.set_query(None);
    root.set_fragment(None);

    let insecure_http_origin = (root.scheme() == "http" && !balance_http_host_is_loopback(&root))
        .then(|| root.origin().ascii_serialization());

    Ok(CodexRelayBalanceEndpoints {
        new_api_status: relay_balance_url(&root, "api/status"),
        new_api_usage: relay_balance_url(&root, "api/usage/token/"),
        new_api_billing_subscription: relay_balance_url(&root, "dashboard/billing/subscription"),
        new_api_billing_usage: relay_balance_url(&root, "dashboard/billing/usage"),
        sub2api_usage: relay_balance_url(&root, "v1/usage"),
        insecure_http_origin,
    })
}

fn balance_http_host_is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

fn ensure_balance_transport_allowed(
    endpoints: &CodexRelayBalanceEndpoints,
    approved_insecure_http_origin: Option<&str>,
) -> Result<(), String> {
    if let Some(required_origin) = endpoints.insecure_http_origin.as_deref() {
        if approved_insecure_http_origin != Some(required_origin) {
            return Err(
                "INSECURE_HTTP_CONFIRM_REQUIRED: 远程 HTTP 中转站会以明文传输 API Key，请确认风险后重试"
                    .to_string(),
            );
        }
    }
    Ok(())
}

fn json_f64(value: Option<&Value>) -> Option<f64> {
    let number = value.and_then(|value| {
        value.as_f64().or_else(|| {
            value
                .as_str()
                .and_then(|text| text.trim().parse::<f64>().ok())
        })
    })?;
    number.is_finite().then_some(number)
}

fn json_trimmed_string(value: Option<&Value>) -> Option<String> {
    let value = value?.as_str()?.trim();
    if value.is_empty() || value.chars().any(char::is_control) {
        return None;
    }
    Some(value.chars().take(120).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewApiQuotaDisplayType {
    Usd,
    Cny,
    Tokens,
}

#[derive(Debug, Clone, Copy)]
struct NewApiQuotaSettings {
    quota_per_unit: f64,
    usd_exchange_rate: f64,
    display_type: NewApiQuotaDisplayType,
}

impl NewApiQuotaSettings {
    fn convert_quota(self, quota: f64) -> Option<f64> {
        let amount = match self.display_type {
            NewApiQuotaDisplayType::Usd => quota / self.quota_per_unit,
            NewApiQuotaDisplayType::Cny => quota / self.quota_per_unit * self.usd_exchange_rate,
            NewApiQuotaDisplayType::Tokens => quota,
        };
        amount.is_finite().then_some(amount)
    }

    fn unit(self) -> &'static str {
        match self.display_type {
            NewApiQuotaDisplayType::Usd => "USD",
            NewApiQuotaDisplayType::Cny => "CNY",
            NewApiQuotaDisplayType::Tokens => "TOKENS",
        }
    }
}

fn parse_new_api_quota_settings(body: &str) -> Option<NewApiQuotaSettings> {
    let payload = serde_json::from_str::<Value>(body).ok()?;
    if payload.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let data = payload.get("data")?;
    let quota_per_unit = json_f64(data.get("quota_per_unit")).filter(|value| *value > 0.0)?;
    let usd_exchange_rate = json_f64(data.get("usd_exchange_rate"))
        .filter(|value| *value > 0.0)
        .unwrap_or(1.0);
    let display_type = match data
        .get("quota_display_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_uppercase)
        .as_deref()
    {
        Some("CNY") => NewApiQuotaDisplayType::Cny,
        Some("TOKENS") => NewApiQuotaDisplayType::Tokens,
        _ => NewApiQuotaDisplayType::Usd,
    };
    Some(NewApiQuotaSettings {
        quota_per_unit,
        usd_exchange_rate,
        display_type,
    })
}

fn parse_new_api_balance(
    body: &str,
    settings: NewApiQuotaSettings,
) -> Result<CodexApiKeyBalance, String> {
    let payload = serde_json::from_str::<Value>(body)
        .map_err(|error| format!("解析 NewAPI 余额响应失败: {}", error))?;
    if payload.get("code").and_then(Value::as_bool) == Some(false) {
        return Err("NewAPI 余额接口返回失败".to_string());
    }
    let data = payload
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| "NewAPI 余额响应缺少 data".to_string())?;
    if data.get("object").and_then(Value::as_str) != Some("token_usage") {
        return Err("NewAPI 余额响应格式不受支持".to_string());
    }
    let unlimited = data
        .get("unlimited_quota")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let convert =
        |key: &str| json_f64(data.get(key)).and_then(|value| settings.convert_quota(value));
    let available_amount = convert("total_available");
    if !unlimited && available_amount.is_none() {
        return Err("NewAPI 余额响应缺少 total_available".to_string());
    }
    Ok(CodexApiKeyBalance {
        provider: "new_api".to_string(),
        balance_kind: if unlimited { "unlimited" } else { "key_quota" }.to_string(),
        available_amount: (!unlimited).then_some(available_amount).flatten(),
        used_amount: convert("total_used"),
        total_amount: convert("total_granted"),
        currency: settings.unit().to_string(),
        unlimited,
        plan_name: json_trimmed_string(data.get("name")),
    })
}

fn parse_new_api_account_balance(
    subscription_body: &str,
    usage_body: &str,
    settings: NewApiQuotaSettings,
) -> Result<CodexApiKeyBalance, String> {
    let subscription = serde_json::from_str::<Value>(subscription_body)
        .map_err(|error| format!("解析 NewAPI 账户总额响应失败: {error}"))?;
    let usage = serde_json::from_str::<Value>(usage_body)
        .map_err(|error| format!("解析 NewAPI 账户用量响应失败: {error}"))?;
    let total_amount = json_f64(subscription.get("hard_limit_usd"))
        .ok_or_else(|| "NewAPI 账户总额响应缺少 hard_limit_usd".to_string())?;
    let used_amount = json_f64(usage.get("total_usage"))
        .map(|value| value / 100.0)
        .ok_or_else(|| "NewAPI 账户用量响应缺少 total_usage".to_string())?;
    let unlimited_sentinel = settings.display_type != NewApiQuotaDisplayType::Tokens
        && (total_amount - 100_000_000.0).abs() < 0.000_001;
    if total_amount < 0.0 || used_amount < 0.0 || unlimited_sentinel {
        return Err("NewAPI 账户账单响应不包含可显示的真实余额".to_string());
    }

    Ok(CodexApiKeyBalance {
        provider: "new_api".to_string(),
        balance_kind: "wallet".to_string(),
        available_amount: Some((total_amount - used_amount).max(0.0)),
        used_amount: Some(used_amount),
        total_amount: Some(total_amount),
        currency: settings.unit().to_string(),
        unlimited: false,
        plan_name: None,
    })
}

fn parse_sub2api_balance(body: &str) -> Result<CodexApiKeyBalance, String> {
    let payload = serde_json::from_str::<Value>(body)
        .map_err(|error| format!("解析 Sub2API 余额响应失败: {}", error))?;
    let data = payload
        .as_object()
        .ok_or_else(|| "Sub2API 余额响应格式不受支持".to_string())?;
    if data.get("isValid").and_then(Value::as_bool) == Some(false) {
        return Err("Sub2API API Key 当前不可用".to_string());
    }

    let mode = data.get("mode").and_then(Value::as_str).unwrap_or_default();
    let quota = data.get("quota").and_then(Value::as_object);
    let wallet_balance = json_f64(data.get("balance"));
    let remaining = json_f64(data.get("remaining"))
        .or_else(|| quota.and_then(|value| json_f64(value.get("remaining"))));
    let unlimited = mode == "unrestricted"
        && wallet_balance.is_none()
        && remaining.is_some_and(|value| value < 0.0);
    let available_amount = if unlimited {
        None
    } else {
        wallet_balance.or(remaining)
    };
    if available_amount.is_none() && !unlimited {
        return Err("Sub2API 未返回可显示的余额或额度".to_string());
    }

    let balance_kind = if unlimited {
        "unlimited"
    } else if wallet_balance.is_some() {
        "wallet"
    } else if mode == "quota_limited" {
        "key_quota"
    } else {
        "subscription"
    };
    let currency = json_trimmed_string(data.get("unit"))
        .or_else(|| quota.and_then(|value| json_trimmed_string(value.get("unit"))))
        .unwrap_or_else(|| "USD".to_string());

    Ok(CodexApiKeyBalance {
        provider: "sub2api".to_string(),
        balance_kind: balance_kind.to_string(),
        available_amount,
        used_amount: quota.and_then(|value| json_f64(value.get("used"))),
        total_amount: quota.and_then(|value| json_f64(value.get("limit"))),
        currency,
        unlimited,
        plan_name: json_trimmed_string(data.get("planName")),
    })
}

async fn read_balance_response(
    mut response: reqwest::Response,
    label: &str,
) -> Result<(reqwest::StatusCode, String), String> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_API_BALANCE_RESPONSE_BYTES as u64)
    {
        return Err(format!("{}响应超过 256 KiB 限制", label));
    }
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("读取{}响应失败: {}", label, error))?
    {
        if body.len() + chunk.len() > MAX_API_BALANCE_RESPONSE_BYTES {
            return Err(format!("{}响应超过 256 KiB 限制", label));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

async fn fetch_new_api_account_balance(
    client: &reqwest::Client,
    endpoints: &CodexRelayBalanceEndpoints,
    api_key: &str,
    settings: NewApiQuotaSettings,
) -> Result<CodexApiKeyBalance, String> {
    let subscription = client
        .get(endpoints.new_api_billing_subscription.clone())
        .bearer_auth(api_key)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| format!("请求 NewAPI 账户总额失败: {error}"))?;
    let (subscription_status, subscription_body) =
        read_balance_response(subscription, "NewAPI 账户总额接口").await?;
    if !subscription_status.is_success() {
        return Err(balance_http_error(subscription_status));
    }

    let usage = client
        .get(endpoints.new_api_billing_usage.clone())
        .bearer_auth(api_key)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| format!("请求 NewAPI 账户用量失败: {error}"))?;
    let (usage_status, usage_body) = read_balance_response(usage, "NewAPI 账户用量接口").await?;
    if !usage_status.is_success() {
        return Err(balance_http_error(usage_status));
    }

    parse_new_api_account_balance(&subscription_body, &usage_body, settings)
}

fn balance_http_error(status: reqwest::StatusCode) -> String {
    match status.as_u16() {
        401 => "余额查询鉴权失败，请检查 API Key".to_string(),
        403 => "余额查询被中转站拒绝，请检查账号或访问限制".to_string(),
        404 | 405 => "当前中转站不支持 NewAPI/Sub2API 余额接口".to_string(),
        _ => format!("余额接口返回 HTTP {}", status.as_u16()),
    }
}

#[tauri::command]
async fn fetch_codex_api_key_balance(
    account_id: String,
    approved_insecure_http_origin: Option<String>,
) -> Result<CodexApiKeyBalance, String> {
    let account = AccountStore::default()
        .list_accounts()?
        .into_iter()
        .find(|account| account.id == account_id)
        .ok_or_else(|| "账号不存在".to_string())?;
    if account.auth_mode.as_deref() != Some("apikey") {
        return Err("只有 API Key 账号可以查询中转站余额".to_string());
    }
    let api_key = account
        .openai_api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "API Key 账号缺少 OPENAI_API_KEY".to_string())?;
    let endpoints = codex_relay_balance_endpoints(account.api_base_url.as_deref())?;
    ensure_balance_transport_allowed(&endpoints, approved_insecure_http_origin.as_deref())?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let same_origin = attempt.previous().last().is_some_and(|previous| {
                previous.scheme() == attempt.url().scheme()
                    && previous.host_str() == attempt.url().host_str()
                    && previous.port_or_known_default() == attempt.url().port_or_known_default()
            });
            if same_origin && attempt.previous().len() < 3 {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(|error| format!("创建余额查询请求失败: {}", error))?;

    let status_response = client
        .get(endpoints.new_api_status.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await;
    if let Ok(response) = status_response {
        if let Ok((status, body)) = read_balance_response(response, "NewAPI 状态接口").await {
            if status.is_success() {
                if let Some(quota_settings) = parse_new_api_quota_settings(&body) {
                    let response = client
                        .get(endpoints.new_api_usage.clone())
                        .bearer_auth(api_key)
                        .header(reqwest::header::ACCEPT, "application/json")
                        .send()
                        .await
                        .map_err(|error| format!("请求 NewAPI 余额失败: {}", error))?;
                    let (status, body) = read_balance_response(response, "NewAPI 余额接口").await?;
                    if status.is_success() {
                        if let Ok(balance) = parse_new_api_balance(&body, quota_settings) {
                            if balance.unlimited {
                                if let Ok(account_balance) = fetch_new_api_account_balance(
                                    &client,
                                    &endpoints,
                                    api_key,
                                    quota_settings,
                                )
                                .await
                                {
                                    return Ok(account_balance);
                                }
                            }
                            return Ok(balance);
                        }
                    } else if !matches!(status.as_u16(), 404 | 405) {
                        return Err(balance_http_error(status));
                    }
                }
            }
        }
    }

    let response = client
        .get(endpoints.sub2api_usage)
        .bearer_auth(api_key)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| format!("请求 Sub2API 余额失败: {}", error))?;
    let (status, body) = read_balance_response(response, "Sub2API 余额接口").await?;
    if !status.is_success() {
        return Err(balance_http_error(status));
    }
    parse_sub2api_balance(&body)
}

#[tauri::command]
fn check_codex_api_key_model_access(account_id: String) -> Result<bool, String> {
    AccountStore::default().check_api_key_model_access(&account_id)
}

#[tauri::command]
fn set_codex_api_key_default_model(
    account_id: String,
    model_id: String,
) -> Result<CodexAccount, String> {
    AccountStore::default().update_api_key_default_model(&account_id, model_id)
}

#[tauri::command]
fn update_codex_account_profile(
    account_id: String,
    account_name: Option<String>,
    tags: Option<Vec<String>>,
    is_hidden: Option<bool>,
) -> Result<CodexAccount, String> {
    AccountStore::default().update_account_profile_with_visibility(
        &account_id,
        account_name,
        tags,
        is_hidden,
    )
}

#[tauri::command]
fn complete_codex_hidden_account_cleanup(account_id: String) -> Result<CodexAccount, String> {
    AccountStore::default().complete_hidden_account_cleanup(&account_id)
}

#[tauri::command]
fn update_codex_api_key_bound_oauth_account(
    account_id: String,
    bound_oauth_account_id: Option<String>,
    bound_oauth_use_local_gateway: Option<bool>,
) -> Result<CodexAccount, String> {
    AccountStore::default().update_api_key_bound_oauth_account(
        &account_id,
        bound_oauth_account_id,
        bound_oauth_use_local_gateway.unwrap_or(false),
    )
}

#[tauri::command]
fn update_codex_account_phone(account_id: String, phone: String) -> Result<CodexAccount, String> {
    AccountStore::default().update_account_phone(&account_id, phone)
}

#[tauri::command]
fn update_codex_account_from_json(
    account_id: String,
    json_content: String,
) -> Result<CodexAccount, String> {
    AccountStore::default().update_account_from_json(&account_id, &json_content)
}

#[tauri::command]
fn export_codex_accounts(
    account_ids: Vec<String>,
    format: Option<String>,
) -> Result<String, String> {
    AccountStore::default().export_accounts(&account_ids, format.as_deref())
}

#[tauri::command]
fn codex_oauth_login_start(app_handle: AppHandle) -> Result<CodexOAuthLoginStartResponse, String> {
    let mut response = oauth::start_oauth_login()?;
    if let Err(error) = start_oauth_callback_listener(app_handle, response.clone()) {
        response.listener_warning = Some(format!(
            "{error}。仍可打开授权页完成登录，并将浏览器地址栏里的完整 localhost 回调地址粘贴到下方手动完成。"
        ));
    }
    Ok(response)
}

#[tauri::command]
fn codex_oauth_open_browser(app_handle: AppHandle, login_id: String) -> Result<(), String> {
    let Some(auth_url) = oauth::auth_url_for_login(&login_id) else {
        return Err("OAuth 授权流程不存在或已过期".to_string());
    };
    // Ensure a live local callback listener exists for this login before opening the browser.
    if !is_oauth_listener_active_for(&login_id) {
        let _ = start_oauth_callback_listener(
            app_handle,
            CodexOAuthLoginStartResponse {
                login_id: login_id.clone(),
                auth_url: auth_url.clone(),
                listener_warning: None,
            },
        );
    }
    // Open the upstream authorize URL directly instead of bouncing through localhost first.
    // A localhost start hop breaks when the local port is excluded (e.g. Hyper-V) or when a
    // browser cancels a speculative Happy-Eyeballs socket before login completes.
    external_url::open(&auth_url)
}

#[tauri::command]
fn codex_oauth_submit_callback_url(login_id: String, callback_url: String) -> Result<(), String> {
    oauth::submit_callback_url(&login_id, &callback_url)
}

#[tauri::command]
async fn codex_oauth_login_completed(login_id: String) -> Result<CodexAccount, String> {
    let tokens = oauth::complete_oauth_login(&login_id).await?;
    AccountStore::default().save_oauth_tokens(
        tokens.id_token,
        tokens.access_token,
        tokens.refresh_token,
    )
}

#[tauri::command]
fn codex_oauth_login_cancel(login_id: Option<String>) -> Result<(), String> {
    let should_stop_listener = match login_id.as_deref() {
        None => true,
        Some(target) => is_oauth_listener_active_for(target),
    };
    oauth::cancel_oauth_login(login_id.as_deref())?;
    if should_stop_listener {
        OAUTH_CALLBACK_LISTENER_GENERATION.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = oauth_active_listener().lock() {
            *guard = None;
        }
    }
    Ok(())
}

#[tauri::command]
async fn refresh_codex_account_token(
    app_handle: AppHandle,
    account_id: String,
) -> Result<CodexAccount, String> {
    let result =
        token_keeper::refresh_access_token_manually(&AccountStore::default(), &account_id).await;
    let _ = app_handle.emit("codex-account-state-updated", ());
    result
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    external_url::open(&url)
}

#[tauri::command]
fn open_path_in_file_manager(path: String) -> Result<(), String> {
    let input = PathBuf::from(path.trim());
    let target = if input.is_dir() {
        input
    } else {
        input
            .parent()
            .map(PathBuf::from)
            .ok_or_else(|| "无法定位文件夹".to_string())?
    };
    open_path_with_system(&target)
}

fn oauth_active_listener() -> &'static Mutex<Option<(u64, String)>> {
    OAUTH_ACTIVE_LISTENER.get_or_init(|| Mutex::new(None))
}

fn is_oauth_listener_active_for(login_id: &str) -> bool {
    let current_gen = OAUTH_CALLBACK_LISTENER_GENERATION.load(Ordering::SeqCst);
    oauth_active_listener()
        .lock()
        .ok()
        .and_then(|guard| {
            guard
                .as_ref()
                .map(|(generation, id)| *generation == current_gen && id == login_id)
        })
        .unwrap_or(false)
}

struct OAuthListenerActiveGuard {
    generation: u64,
}

impl Drop for OAuthListenerActiveGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = oauth_active_listener().lock() {
            if guard
                .as_ref()
                .is_some_and(|(generation, _)| *generation == self.generation)
            {
                *guard = None;
            }
        }
    }
}

struct OAuthCallbackSession {
    login_id: String,
    auth_url: String,
    result_path: String,
    result_deadline: Option<Instant>,
    accepted_callback: Option<[u8; 32]>,
}

struct ActiveConnectionPermit {
    counter: Arc<AtomicUsize>,
}

impl Drop for ActiveConnectionPermit {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

fn is_transient_accept_error(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::Interrupted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::TimedOut
            | io::ErrorKind::BrokenPipe
    ) {
        return true;
    }
    // Windows Winsock transient accept errors (WSAECONNABORTED, WSAECONNRESET, WSAENOBUFS)
    // happen regularly when Chromium Happy-Eyeballs cancels the losing IPv4/IPv6 race.
    matches!(error.raw_os_error(), Some(10053 | 10054 | 10055))
}

fn read_oauth_request_line(stream: &mut TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let mut total_bytes = 0usize;
    loop {
        match reader.read_line(&mut request_line) {
            Ok(0) => return None,
            Ok(n) => {
                total_bytes += n;
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let trimmed = request_line.trim_end_matches(['\r', '\n']).to_string();
    if trimmed.is_empty() {
        return None;
    }
    // Consume the remaining HTTP headers (up to MAX_OAUTH_HEADER_BYTES) so closing the socket
    // sends a clean TCP FIN instead of RST. Even if large localhost cookies exceed the budget,
    // still honor the parsed request line so OAuth callback succeeds.
    let mut header_line = String::new();
    while total_bytes < MAX_OAUTH_HEADER_BYTES {
        header_line.clear();
        match reader.read_line(&mut header_line) {
            Ok(0) => break,
            Ok(n) => {
                total_bytes += n;
                if header_line == "\r\n" || header_line == "\n" {
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    Some(trimmed)
}

fn handle_oauth_callback_connection(
    mut stream: TcpStream,
    generation: u64,
    session: Arc<Mutex<OAuthCallbackSession>>,
    app_handle: AppHandle,
    _permit: ActiveConnectionPermit,
) {
    if stream.set_nonblocking(false).is_err()
        || stream.set_read_timeout(Some(OAUTH_SOCKET_IO_TIMEOUT)).is_err()
        || stream
            .set_write_timeout(Some(OAUTH_SOCKET_IO_TIMEOUT))
            .is_err()
    {
        return;
    }
    let Some(request_line) = read_oauth_request_line(&mut stream) else {
        return;
    };
    if OAUTH_CALLBACK_LISTENER_GENERATION.load(Ordering::SeqCst) != generation {
        return;
    }

    let (action, login_id, auth_url, result_path) = {
        let Ok(mut guard) = session.lock() else {
            return;
        };
        let login_id = guard.login_id.clone();
        let auth_url = guard.auth_url.clone();
        let result_path = guard.result_path.clone();
        let action = oauth_browser_action(
            &request_line,
            &login_id,
            &result_path,
            &mut guard.accepted_callback,
        );
        if matches!(action, OAuthBrowserAction::Redirect { first: true }) {
            guard.result_deadline = Some(Instant::now() + Duration::from_secs(45));
        }
        (action, login_id, auth_url, result_path)
    };

    match action {
        OAuthBrowserAction::StartRedirect => {
            let _ = write_oauth_response(&mut stream, "303 See Other", Some(&auth_url), "");
        }
        OAuthBrowserAction::Redirect { first } => {
            let _ = write_oauth_response(&mut stream, "303 See Other", Some(&result_path), "");
            if first {
                let _ = app_handle.emit(
                    "codex-oauth-callback-received",
                    CodexOAuthCallbackEvent {
                        login_id,
                        ok: true,
                        message: "已收到 OAuth 回调，正在保存账号".to_string(),
                    },
                );
                focus_oauth_window(&app_handle);
            }
        }
        OAuthBrowserAction::InvalidCallback(error) => {
            let _ = write_oauth_response(
                &mut stream,
                "400 Bad Request",
                None,
                &oauth_callback_html(false),
            );
            let _ = app_handle.emit(
                "codex-oauth-callback-received",
                CodexOAuthCallbackEvent {
                    login_id,
                    ok: false,
                    message: error,
                },
            );
        }
        OAuthBrowserAction::ResultPage => {
            let _ = write_oauth_response(&mut stream, "200 OK", None, &oauth_callback_html(true));
        }
        OAuthBrowserAction::ReturnToApp => {
            let status = if focus_oauth_window(&app_handle) {
                "204 No Content"
            } else {
                "503 Service Unavailable"
            };
            let _ = write_oauth_response(&mut stream, status, None, "");
        }
        OAuthBrowserAction::Favicon => {
            let _ = write_oauth_response(&mut stream, "204 No Content", None, "");
        }
        OAuthBrowserAction::NotFound => {
            let _ = write_oauth_response(&mut stream, "404 Not Found", None, "");
        }
    }
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}

fn start_oauth_callback_listener(
    app_handle: AppHandle,
    login: CodexOAuthLoginStartResponse,
) -> Result<(), String> {
    // Let a previous browser handoff release the callback port before rebinding.
    let generation = OAUTH_CALLBACK_LISTENER_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let mut listeners = bind_oauth_callback_listeners()?;
    for listener in &listeners {
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("OAuth 回调监听配置失败: {error}"))?;
    }
    if let Ok(mut guard) = oauth_active_listener().lock() {
        *guard = Some((generation, login.login_id.clone()));
    }

    thread::spawn(move || {
        let _active_guard = OAuthListenerActiveGuard { generation };
        let login_id = login.login_id.clone();
        let login_deadline = Instant::now() + Duration::from_secs(30 * 60);
        let session = Arc::new(Mutex::new(OAuthCallbackSession {
            login_id: login.login_id,
            auth_url: login.auth_url,
            result_path: format!("/auth/result/{login_id}"),
            result_deadline: None,
            accepted_callback: None,
        }));
        let active_connections = Arc::new(AtomicUsize::new(0));

        loop {
            let result_deadline = session.lock().ok().and_then(|guard| guard.result_deadline);
            if Instant::now() >= result_deadline.unwrap_or(login_deadline)
                || OAUTH_CALLBACK_LISTENER_GENERATION.load(Ordering::SeqCst) != generation
                || (result_deadline.is_none() && !oauth::is_login_active(&login_id))
            {
                break;
            }

            let mut accepted_any = false;
            let mut fatal_indices = Vec::new();
            let mut last_fatal_error = None;
            for (index, listener) in listeners.iter().enumerate() {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            accepted_any = true;
                            let current = active_connections.fetch_add(1, Ordering::AcqRel);
                            if current >= MAX_OAUTH_CONCURRENT_CONNECTIONS {
                                active_connections.fetch_sub(1, Ordering::AcqRel);
                                drop(stream);
                                break;
                            }
                            let permit = ActiveConnectionPermit {
                                counter: Arc::clone(&active_connections),
                            };
                            let session_clone = Arc::clone(&session);
                            let app_clone = app_handle.clone();
                            thread::spawn(move || {
                                handle_oauth_callback_connection(
                                    stream,
                                    generation,
                                    session_clone,
                                    app_clone,
                                    permit,
                                );
                            });
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                        Err(error) if is_transient_accept_error(&error) => {
                            accepted_any = true;
                            continue;
                        }
                        Err(error) => {
                            last_fatal_error = Some(error);
                            fatal_indices.push(index);
                            break;
                        }
                    }
                }
            }
            for index in fatal_indices.into_iter().rev() {
                listeners.remove(index);
            }
            if listeners.is_empty() {
                if let Some(error) = last_fatal_error {
                    let _ = app_handle.emit(
                        "codex-oauth-callback-received",
                        CodexOAuthCallbackEvent {
                            login_id: login_id.clone(),
                            ok: false,
                            message: format!("OAuth 回调监听失败: {error}"),
                        },
                    );
                }
                break;
            }
            if !accepted_any {
                thread::sleep(Duration::from_millis(25));
            }
        }
    });
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum OAuthBrowserAction {
    StartRedirect,
    Redirect { first: bool },
    InvalidCallback(String),
    ResultPage,
    ReturnToApp,
    Favicon,
    NotFound,
}

fn oauth_browser_action(
    request_line: &str,
    login_id: &str,
    result_path: &str,
    accepted_callback: &mut Option<[u8; 32]>,
) -> OAuthBrowserAction {
    let mut fields = request_line.split_ascii_whitespace();
    let (Some(method), Some(target)) = (fields.next(), fields.next()) else {
        return OAuthBrowserAction::NotFound;
    };
    // Only the flow that passed OAuth state validation gets a return URL.
    if accepted_callback.is_some() && target == result_path {
        return match method {
            "GET" => OAuthBrowserAction::ResultPage,
            "POST" => OAuthBrowserAction::ReturnToApp,
            _ => OAuthBrowserAction::NotFound,
        };
    }
    if method != "GET" {
        return OAuthBrowserAction::NotFound;
    }
    if accepted_callback.is_none()
        && target.strip_prefix(OAUTH_BROWSER_START_PREFIX) == Some(login_id)
    {
        return OAuthBrowserAction::StartRedirect;
    }
    if target == "/favicon.ico" {
        return OAuthBrowserAction::Favicon;
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/auth/callback" {
        return OAuthBrowserAction::NotFound;
    }

    let fingerprint: [u8; 32] = Sha256::digest(target.as_bytes()).into();
    if let Some(accepted) = accepted_callback {
        // A browser retry can reload the result without exchanging the code again.
        return if *accepted == fingerprint {
            OAuthBrowserAction::Redirect { first: false }
        } else {
            OAuthBrowserAction::NotFound
        };
    }
    let callback_url = format!("{}?{query}", oauth::redirect_uri());
    match oauth::submit_callback_url(login_id, &callback_url) {
        Ok(()) => {
            *accepted_callback = Some(fingerprint);
            OAuthBrowserAction::Redirect { first: true }
        }
        Err(error) => OAuthBrowserAction::InvalidCallback(error),
    }
}

fn write_oauth_response(
    mut stream: impl Write,
    status: &str,
    location: Option<&str>,
    body: &str,
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n"
    )?;
    if let Some(location) = location {
        write!(stream, "Location: {location}\r\n")?;
    }
    if status != "204 No Content" {
        write!(stream, "Content-Length: {}\r\n", body.len())?;
    }
    if !body.is_empty() {
        write!(stream, "Content-Type: text/html; charset=utf-8\r\n")?;
    }
    write!(stream, "\r\n{body}")
}

fn focus_oauth_window(app: &AppHandle) -> bool {
    let Some(window) = app.get_webview_window("main") else {
        return false;
    };
    app.run_on_main_thread(move || {
        let _ = window.unminimize();
        let _ = window.show();
        if window.set_focus().is_err() || !window.is_focused().unwrap_or(false) {
            let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
        }
    })
    .is_ok()
}

fn oauth_callback_html(success: bool) -> String {
    let (status_class, icon, title, description, actions) = if success {
        (
            "success",
            "✓",
            "授权回调已收到",
            "请在 Codex Switcher 中查看账号保存结果。",
            r#"
      <div class="actions">
        <button id="returnButton" type="button">返回 Codex Switcher</button>
      </div>
      <p id="returnStatus" class="hint" role="status" hidden>暂时无法从此页唤回应用，请从程序坞或任务栏切回 Codex Switcher。</p>
      <p class="hint">可用 ⌘W（Mac）或 Ctrl+W（Windows / Linux）关闭此标签页。</p>
      <script>
        const button = document.getElementById('returnButton');
        const returnStatus = document.getElementById('returnStatus');
        button.addEventListener('click', async () => {
          button.disabled = true;
          returnStatus.hidden = true;
          const controller = new AbortController();
          const timeout = setTimeout(() => controller.abort(), 2000);
          try {
            const response = await fetch(location.pathname, {
              method: 'POST',
              redirect: 'error',
              signal: controller.signal
            });
            if (response.status === 204) return;
          } catch (_) {
            // The short-lived callback listener may have already stopped.
          } finally {
            clearTimeout(timeout);
            button.disabled = false;
          }
          returnStatus.hidden = false;
        });
        window.close();
      </script>"#,
        )
    } else {
        (
            "error",
            "!",
            "授权回调失败",
            "请回到 Codex Switcher 查看错误，或复制地址栏里的完整回调地址手动完成。",
            "",
        )
    };
    format!(
        r#"<!doctype html>
<html lang="zh-CN">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>Codex OAuth</title>
    <style>
      :root {{
        color-scheme: light;
        font-family: Inter, -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", sans-serif;
        background: #f5f7fb;
        color: #111827;
      }}
      * {{ box-sizing: border-box; }}
      body {{
        min-height: 100vh;
        margin: 0;
        display: grid;
        place-items: center;
        padding: 28px;
        background:
          radial-gradient(circle at 16% 12%, rgba(37, 99, 235, 0.16), transparent 34%),
          radial-gradient(circle at 84% 18%, rgba(14, 165, 168, 0.18), transparent 30%),
          linear-gradient(180deg, #f8fbff 0%, #eef4fb 100%);
      }}
      .card {{
        width: min(480px, 100%);
        padding: 34px 32px 30px;
        border: 1px solid #dbe4ef;
        border-radius: 18px;
        background: rgba(255, 255, 255, 0.92);
        text-align: center;
      }}
      .icon {{
        width: 64px;
        height: 64px;
        margin: 0 auto 18px;
        display: grid;
        place-items: center;
        border-radius: 999px;
        font-size: 34px;
        font-weight: 800;
      }}
      .success .icon {{
        color: #047857;
        background: linear-gradient(135deg, #d1fae5, #ecfdf5);
      }}
      .error .icon {{
        color: #dc2626;
        background: linear-gradient(135deg, #fee2e2, #fff1f2);
      }}
      h1 {{
        margin: 0;
        font-size: 28px;
        line-height: 1.25;
        letter-spacing: -0.02em;
      }}
      p {{
        margin: 14px 0 0;
        color: #526174;
        font-size: 16px;
        line-height: 1.7;
      }}
      .actions {{
        margin-top: 24px;
        display: flex;
        justify-content: center;
        gap: 12px;
      }}
      button {{
        border: 0;
        border-radius: 10px;
        padding: 11px 18px;
        cursor: pointer;
        color: #fff;
        font-weight: 700;
        background: linear-gradient(135deg, #2563eb, #0ea5a8);
      }}
      button:disabled {{ cursor: wait; opacity: 0.7; }}
      .hint {{
        margin-top: 16px;
        color: #64748b;
        font-size: 13px;
      }}
    </style>
  </head>
  <body>
    <main class="card {status_class}">
      <div class="icon" aria-hidden="true">{icon}</div>
      <h1>{title}</h1>
      <p>{description}</p>
      {actions}
    </main>
  </body>
</html>"#,
    )
}

fn bind_oauth_callback_listeners() -> Result<Vec<TcpListener>, String> {
    let port = oauth::CALLBACK_PORT;
    let mut ipv4 = bind_tcp_listener_with_retries(port, 10);
    let mut ipv6 = bind_ipv6_listener_with_retries(port, 10);

    let ipv4_in_use = ipv4
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::AddrInUse);
    let ipv6_in_use = ipv6
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::AddrInUse);
    if ipv4_in_use || ipv6_in_use {
        let reclaim_result = reclaim_oauth_callback_port();
        if ipv4_in_use {
            ipv4 = bind_tcp_listener_with_retries(port, 40);
        }
        if ipv6_in_use {
            ipv6 = bind_ipv6_listener_with_retries(port, 40);
        }
        if ipv4.is_err() && ipv6.is_err() {
            reclaim_result?;
        }
    }

    let mut listeners = Vec::with_capacity(2);
    let mut last_error = None;
    match ipv4 {
        Ok(listener) => listeners.push(listener),
        Err(error) => last_error = Some(error),
    }
    match ipv6 {
        Ok(listener) => listeners.push(listener),
        Err(error) => {
            if last_error.is_none() {
                last_error = Some(error);
            }
        }
    }
    if listeners.is_empty() {
        return Err(format_oauth_callback_bind_error(last_error.unwrap_or_else(
            || io::Error::new(io::ErrorKind::AddrInUse, "端口被占用"),
        )));
    }
    Ok(listeners)
}

fn bind_ipv6_listener_with_retries(port: u16, attempts: usize) -> io::Result<TcpListener> {
    let mut last_error = None;
    for attempt in 0..attempts.max(1) {
        match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
            Ok(listener) => return Ok(listener),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                last_error = Some(error);
                if attempt + 1 < attempts.max(1) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrInUse, "端口被占用")))
}

fn bind_tcp_listener_with_retries(port: u16, attempts: usize) -> io::Result<TcpListener> {
    let mut last_error = None;
    for attempt in 0..attempts.max(1) {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => return Ok(listener),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                last_error = Some(error);
                if attempt + 1 < attempts.max(1) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrInUse, "端口被占用")))
}

fn format_oauth_callback_bind_error(error: io::Error) -> String {
    format!(
        "OAuth 回调端口 {} 启动失败: {}",
        oauth::CALLBACK_PORT,
        error
    )
}

fn reclaim_oauth_callback_port() -> Result<(), String> {
    let port = oauth::CALLBACK_PORT;
    let pids = api_service::listener_pids_on_port(port)?;
    if pids.is_empty() {
        return Err(format!(
            "OAuth 回调端口 {} 被占用，但无法识别占用进程，请稍后重试",
            port
        ));
    }

    let current_pid = std::process::id();
    for pid in pids {
        if pid == current_pid {
            // A previous authorization listener belongs to this app. Its generation has already
            // been invalidated and the retry loop will wait for that thread to release the port.
            continue;
        }
        api_service::terminate_pid(pid).map_err(|error| {
            format!(
                "OAuth 回调端口 {} 被进程 PID {} 占用，自动清理失败: {}",
                port, pid, error
            )
        })?;
    }
    Ok(())
}

fn open_path_with_system(path: &PathBuf) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let status = system_command::new("/usr/bin/open")
            .arg(path)
            .status()
            .map_err(|error| format!("打开文件夹失败: {}", error))?;
        if status.success() {
            Ok(())
        } else {
            Err("打开文件夹失败".to_string())
        }
    }
    #[cfg(target_os = "windows")]
    {
        let mut command = Command::new("explorer.exe");
        command.arg(path);
        hide_command_window(&mut command);
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("打开文件夹失败: {}", error))
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let status = Command::new("xdg-open")
            .arg(path)
            .status()
            .map_err(|error| format!("打开文件夹失败: {}", error))?;
        if status.success() {
            Ok(())
        } else {
            Err("打开文件夹失败".to_string())
        }
    }
}

#[cfg(windows)]
fn hide_command_window(command: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[tauri::command]
fn delete_codex_account(account_id: String) -> Result<(), String> {
    AccountStore::default().delete_account(&account_id)
}

#[tauri::command]
async fn switch_codex_account(
    account_id: String,
    instance_id: Option<String>,
) -> Result<CodexAccountSwitchResult, String> {
    let account_id = AccountStore::default().resolve_account_id(&account_id)?;
    let instance_id = instance_id.unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    let selected_instance = instances::resolve_instance_location(&instance_id)?;
    let selected_codex_home = selected_instance.codex_home;
    let selected_account_store = AccountStore::new_for_instance(
        switcher_account_dir(),
        selected_codex_home.clone(),
        &selected_instance.id,
    );
    let accounts = AccountStore::default().list_accounts()?;
    let target = accounts
        .iter()
        .find(|account| account.id == account_id)
        .ok_or_else(|| "账号不存在".to_string())?;
    let oauth_account_id = if target.auth_mode.as_deref() == Some("apikey") {
        target.bound_oauth_account_id.clone()
    } else {
        Some(target.id.clone())
    };
    let switch_settings = read_switcher_settings()?;
    // Discover before stopping the instance or replacing its working configuration.
    let model_catalog = if target.auth_mode.as_deref() == Some("apikey") {
        let models = fetch_codex_api_key_models_for_account(target)
            .await
            .map_err(|error| format!("获取模型列表失败，未切换账号：{error}"))?;
        Some(api_model_catalog::encode_with_settings(
            &models,
            &switch_settings.api_model_settings,
        )?)
    } else {
        None
    };
    if let Some(oauth_account_id) = oauth_account_id {
        token_keeper::ensure_fresh_access_token_for_store(
            &selected_account_store,
            &oauth_account_id,
            "切换账号前 Token 需要续期",
        )
        .await?;
    }
    tauri::async_runtime::spawn_blocking(move || {
        instances::run_with_instance_restarted(&instance_id, |instance| {
            let codex_home = PathBuf::from(&instance.codex_home);
            // 仅在用户启用重置选项时清空旧配置；默认保留自定义配置。
            if switch_settings.reset_config_on_account_switch
                && codex_home_needs_config_reset_before_switch(&codex_home)
            {
                // The destination provider is repaired after switching accounts.
                reset_codex_config_for_switch(&instance.id, false)?;
            }
            let account_store = AccountStore::new_for_instance(
                switcher_account_dir(),
                codex_home.clone(),
                &instance.id,
            );
            let session_store = SessionStore::new(codex_home.clone());
            // Install the destination catalog before migrating saved thread models.
            // Otherwise repair still sees the previous account's model defaults.
            let account = account_store.switch_account(&account_id)?;
            if let Some(catalog) = &model_catalog {
                api_model_catalog::install_with_settings(
                    &codex_home,
                    &account_id,
                    catalog,
                    &switch_settings.api_model_settings,
                )
                .map_err(|error| {
                    format!("账号已切换，但模型目录或 API 偏好写入失败，请重试：{error}")
                })?;
            }
            let mut switched = account_switch_result_after_configuration(
                &session_store,
                account,
                switch_settings.repair_sessions_on_account_switch,
            )?;
            if switch_settings.repair_sessions_on_account_switch {
                if let Err(error) = session_store.hydrate_missing_history_projections(None) {
                    let warning = format!("配置已更新，但分页历史重建未完成：{error}");
                    switched.warning = Some(match switched.warning {
                        Some(previous) => format!("{previous}；{warning}"),
                        None => warning,
                    });
                }
            }
            Ok(switched)
        })
    })
    .await
    .map_err(|error| format!("切换账号任务失败：{error}"))?
}

/// API Key 账号「同步配置」的进度事件名；payload 为 [`ApiKeyAccountSyncProgress`]。
pub(crate) const API_KEY_ACCOUNT_SYNC_PROGRESS_EVENT: &str = "codex-api-key-account-sync-progress";

/// API Key 账号同步配置的阶段：0 关闭实例并同步配置，1 切号会话修复，2 全部会话完整历史修复，3 重新打开实例。
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiKeyAccountSyncProgress {
    pub step: u8,
}

/// API Key 账号「同步配置」的结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiKeyAccountSyncSummary {
    pub instance_id: String,
    pub instance_name: String,
    pub account: CodexAccount,
    pub synchronized_session_provider_count: usize,
    pub session_count: usize,
    pub repair_message: String,
    pub message: String,
    pub warning: Option<String>,
}

/// API Key 账号「启动」：与 OpenCodex / API 服务的「同步配置」保持同一套流程——
/// 停止实例 → 重置基础配置并写入该 API Key 的 Provider 路由与模型目录 → 一键修复会话
/// （切号修复 + 恢复全部完整会话）→ 成功后重新打开实例。修复期间实例保持关闭，失败则不打开。
#[tauri::command]
async fn sync_api_key_account_to_instance(
    app_handle: AppHandle,
    account_id: String,
    instance_id: Option<String>,
) -> Result<ApiKeyAccountSyncSummary, String> {
    let instance_id = instance_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value != "__default__")
        .unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    let selected_instance = instances::resolve_instance_location(&instance_id)?;
    let selected_account_store = AccountStore::new_for_instance(
        switcher_account_dir(),
        selected_instance.codex_home,
        &selected_instance.id,
    );
    let accounts = AccountStore::default().list_accounts()?;
    let target = accounts
        .iter()
        .find(|account| account.id == account_id)
        .ok_or_else(|| "账号不存在".to_string())?;
    if target.auth_mode.as_deref() != Some("apikey") {
        return Err("该账号不是 API Key 账号，请使用普通切换".to_string());
    }
    // 先在异步上下文完成网络操作：拉取模型目录、续期绑定的 OAuth Token，再进入阻塞流程。
    let models = fetch_codex_api_key_models_for_account(target)
        .await
        .map_err(|error| format!("获取模型列表失败，未同步配置：{error}"))?;
    let switch_settings = read_switcher_settings()?;
    let model_catalog =
        api_model_catalog::encode_with_settings(&models, &switch_settings.api_model_settings)?;
    if let Some(oauth_account_id) = target.bound_oauth_account_id.clone() {
        token_keeper::ensure_fresh_access_token_for_store(
            &selected_account_store,
            &oauth_account_id,
            "同步配置前 Token 需要续期",
        )
        .await?;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let emit = |step: u8| {
            let _ = app_handle.emit(
                API_KEY_ACCOUNT_SYNC_PROGRESS_EVENT,
                ApiKeyAccountSyncProgress { step },
            );
        };
        emit(0);
        let (instance_name, switched, outcome) =
            instances::run_with_instance_opened_on_success(&instance_id, |instance| {
                let codex_home = PathBuf::from(&instance.codex_home);
                if switch_settings.reset_config_on_account_switch
            && codex_home_needs_config_reset_before_switch(&codex_home) {
                    // Repair once after installing the destination configuration.
                    reset_codex_config_for_switch(&instance.id, false)?;
                }
                let account_store = AccountStore::new_for_instance(
                    switcher_account_dir(),
                    codex_home.clone(),
                    &instance.id,
                );
                let session_store = SessionStore::new(codex_home.clone());
                let account = account_store.switch_account(&account_id)?;
                api_model_catalog::install_with_settings(
                    &codex_home, &account_id, &model_catalog, &switch_settings.api_model_settings,
                ).map_err(|error| format!("账号已切换，但模型目录或 API 偏好写入失败，请重试：{error}"))?;
                let switched = account_switch_result_before_full_repair(&session_store, account, switch_settings.repair_sessions_on_account_switch)?;
                let mut report = |step: u8| emit(step);
                let mut outcome = repair_sessions_on_switch(
                    &session_store,
                    &mut report,
                    switch_settings.repair_sessions_on_account_switch,
                ).map_err(|error| format!("配置已同步，但一键修复会话失败：{error}"))?;
                outcome.include_switch_warning(switched.warning.clone());
                emit(3);
                Ok((instance.name.clone(), switched, outcome))
            })?;
        let repair_message = if switch_settings.repair_sessions_on_account_switch {
            one_click_repair_message(&outcome)
        } else { "已跳过自动会话修复，保留现有会话".to_string() };
        let warning = (!outcome.warnings.is_empty()).then(|| outcome.warnings.join("；"));
        let message = if switch_settings.repair_sessions_on_account_switch {
            format!(
                "实例“{instance_name}”已同步到 API Key 账号并重新打开；同步 {} 条已有会话；{repair_message}",
                switched.synchronized_session_provider_count
            )
        } else {
            format!("实例“{instance_name}”已同步到 API Key 账号并重新打开；{repair_message}")
        };
        Ok(ApiKeyAccountSyncSummary {
            instance_id,
            instance_name,
            account: switched.account,
            synchronized_session_provider_count: switched.synchronized_session_provider_count,
            session_count: outcome.session_count,
            repair_message,
            message,
            warning,
        })
    })
    .await
    .map_err(|error| format!("API Key 账号同步配置任务失败：{error}"))?
}

/// 切换账号前是否需要先重置 config.toml：已接入 OpenCodex、本地 API 服务，或 `model_provider` 指向非官方 Provider（API Key）。
pub(crate) fn codex_home_needs_config_reset_before_switch(codex_home: &Path) -> bool {
    if instances::codex_home_has_opencodex_routing(codex_home)
        || api_service::codex_home_has_api_service_routing(codex_home)
    {
        return true;
    }
    codex_config_uses_custom_model_provider(&codex_home.join("config.toml"))
}

fn codex_config_uses_custom_model_provider(config_path: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(config_path) else {
        return false;
    };
    let Ok(document) = content.parse::<toml_edit::Document>() else {
        return false;
    };
    document
        .get("model_provider")
        .and_then(toml_edit::Item::as_str)
        .map(str::trim)
        .is_some_and(|provider| !provider.is_empty() && provider != "openai")
}

#[cfg(test)]
fn switch_account_and_sync_session_provider(
    account_store: &AccountStore,
    session_store: &SessionStore,
    account_id: &str,
) -> Result<CodexAccountSwitchResult, String> {
    switch_account_with_session_options(account_store, session_store, account_id, true)
}

pub(crate) fn switch_account_with_session_options(
    account_store: &AccountStore,
    session_store: &SessionStore,
    account_id: &str,
    repair_sessions: bool,
) -> Result<CodexAccountSwitchResult, String> {
    let account = account_store.switch_account(account_id)?;
    account_switch_result_after_configuration(session_store, account, repair_sessions)
}

fn account_switch_result_after_configuration(
    session_store: &SessionStore,
    account: CodexAccount,
    repair_sessions: bool,
) -> Result<CodexAccountSwitchResult, String> {
    let (synchronized_session_provider_count, warnings) = if repair_sessions {
        prepare_sessions_after_configuration_change(session_store)?
    } else {
        // Sidebar continuity is part of switching accounts. The optional repair
        // setting only controls mutations to saved sessions and their indexes.
        let warnings = session_store
            .preserve_account_scoped_local_projects()
            .err()
            .map(|error| format!("配置已更新，但账号侧栏项目同步未完成：{error}"))
            .into_iter()
            .collect();
        (0, warnings)
    };
    Ok(CodexAccountSwitchResult {
        account,
        synchronized_session_provider_count,
        warning: (!warnings.is_empty()).then(|| warnings.join("；")),
    })
}

/// A full repair follows immediately; synchronize the database here without
/// scanning and rewriting every rollout twice.
pub(crate) fn account_switch_result_before_full_repair(
    session_store: &SessionStore,
    account: CodexAccount,
    repair_sessions: bool,
) -> Result<CodexAccountSwitchResult, String> {
    let mut result = account_switch_result_after_configuration(session_store, account, false)?;
    if repair_sessions {
        let provider = session_store.read_target_provider()?;
        let mut warnings = result.warning.take().into_iter().collect::<Vec<_>>();
        result.synchronized_session_provider_count =
            synchronize_session_provider(session_store, &provider, &mut warnings);
        result.warning = (!warnings.is_empty()).then(|| warnings.join("；"));
    }
    Ok(result)
}

fn synchronize_session_provider(
    session_store: &SessionStore,
    provider: &str,
    warnings: &mut Vec<String>,
) -> usize {
    match session_store.synchronize_model_provider(provider) {
        Ok(count) => count,
        Err(error) => {
            warnings.push(format!(
                "配置已更新，但会话数据库 Provider 同步未完成：{error}"
            ));
            0
        }
    }
}

/// 调用方须已停止目标实例；统一修复会话路由、模型和图片，再允许重新打开实例。
pub(crate) fn prepare_sessions_after_configuration_change(
    session_store: &SessionStore,
) -> Result<(usize, Vec<String>), String> {
    let _sqlite_backup_scope = session::SqliteBackupScope::enter();
    let provider = session_store.read_target_provider()?;
    let mut warnings = Vec::new();
    if let Err(error) = session_store.preserve_account_scoped_local_projects() {
        warnings.push(format!("配置已更新，但账号侧栏项目同步未完成：{error}"));
    }
    let synchronized = synchronize_session_provider(session_store, &provider, &mut warnings);
    match session_store.repair_model_compatibility(&provider) {
        Ok(summary) => warnings.extend(summary.warnings),
        Err(error) => warnings.push(format!(
            "配置已更新，但会话 Provider 或模型修复未完成：{error}。请在会话页点击“恢复完整会话”后重试"
        )),
    }
    match session_store.preserve_images_before_restart() {
        Ok(image_warnings) => warnings.extend(image_warnings),
        Err(error) => warnings.push(format!(
            "配置已更新，但历史图片恢复未完成：{error}。请在会话页点击“恢复完整会话”后重试"
        )),
    }
    Ok((synchronized, warnings))
}

/// 启动实例的结果：附带本次为它顺带拉起的依赖服务名称。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexInstanceLaunchResult {
    pub instance: instances::CodexInstance,
    pub started_services: Vec<String>,
}

/// 启动 Codex 实例前，先确保它依赖的本地服务在运行：
/// 已接入 OpenCodex 的实例先拉起 OpenCodex Engine；已接入 API 服务的实例先拉起 CLIProxyAPI。
#[tauri::command]
async fn launch_codex_instance_with_services(
    app: AppHandle,
    backend: tauri::State<'_, Arc<opencodex::OpenCodexBackend>>,
    instance_id: String,
) -> Result<CodexInstanceLaunchResult, String> {
    let backend = Arc::clone(backend.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let instance = instances::resolve_instance(&instance_id)?;
        let mut started_services = Vec::new();
        if instance.open_codex_connected {
            let instance_backend = backend.for_instance(Some(&instance.id))?;
            if instance_backend
                .ensure_service_running()
                .map_err(|error| format!("启动 OpenCodex 服务失败：{error}"))?
            {
                started_services.push("OpenCodex".to_string());
            }
        }
        if instance.api_service_connected
            && api_service::ensure_service_started(&app)
                .map_err(|error| format!("启动 API 服务失败：{error}"))?
        {
            started_services.push("API 服务".to_string());
        }
        let launched = instances::launch_codex_instance(instance.id.clone())?;
        Ok(CodexInstanceLaunchResult {
            instance: launched,
            started_services,
        })
    })
    .await
    .map_err(|error| format!("启动实例任务失败：{error}"))?
}

#[tauri::command]
fn restart_codex_app(instance_id: Option<String>) -> Result<String, String> {
    let instance_id = instance_id.unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    let instance = instances::restart_codex_instance(instance_id)?;
    Ok(format!("已重启 Codex 实例“{}”", instance.name))
}

#[tauri::command]
async fn repair_codex_session_model_compatibility(
    instance_id: Option<String>,
) -> Result<CodexSessionModelCompatibilityRepairSummary, String> {
    let instance_id = instance_id.unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    tauri::async_runtime::spawn_blocking(move || {
        instances::run_with_instance_restarted(&instance_id, |instance| {
            let session_store = SessionStore::new(PathBuf::from(&instance.codex_home));
            let target_provider = session_store.read_target_provider()?;
            let mut summary = session_store.repair_model_compatibility(&target_provider)?;
            if let Err(error) = session_store.hydrate_missing_history_projections(None) {
                summary
                    .warnings
                    .push(format!("分页历史重建未完成：{error}"));
            }
            Ok(summary)
        })
    })
    .await
    .map_err(|error| format!("切号会话修复任务失败：{error}"))?
}

/// 「一键修复」结果：切号会话修复 + 当前实例全部会话的完整历史修复。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionOneClickRepairSummary {
    pub instance_id: String,
    pub instance_name: String,
    /// 修复前实例是否在运行；修复后实例保持关闭，由前端询问是否重启。
    pub instance_was_running: bool,
    pub session_count: usize,
    pub model_compatibility: CodexSessionModelCompatibilityRepairSummary,
    pub visibility: CodexSessionVisibilityRepairSummary,
    pub warnings: Vec<String>,
    pub message: String,
}

/// 一键修复：先做切号会话修复（Provider 前缀 / 模型 / 加密引用），再对当前实例下所有会话执行
/// 「恢复完整会话」（deep 可见性修复）。全程只停止一次 Codex，且不自动重启。
///
/// 耗时可能很长，必须放到阻塞线程池执行，否则会卡住主线程（前端表现为系统忙碌光标、无法操作）。
#[tauri::command]
async fn codex_one_click_repair_sessions(
    app_handle: AppHandle,
    instance_id: Option<String>,
) -> Result<CodexSessionOneClickRepairSummary, String> {
    tauri::async_runtime::spawn_blocking(move || {
        one_click_repair_sessions_blocking(instance_id.as_deref(), |step| {
            let _ = app_handle.emit(
                ONE_CLICK_REPAIR_PROGRESS_EVENT,
                OneClickRepairProgress { step },
            );
        })
    })
    .await
    .map_err(|error| format!("一键修复任务失败：{error}"))?
}

/// 一键修复的进度事件名；payload 为 [`OneClickRepairProgress`]。
pub(crate) const ONE_CLICK_REPAIR_PROGRESS_EVENT: &str = "codex-one-click-repair-progress";

/// 一键修复的阶段：0 停止 Codex，1 切号会话修复，2 全部会话完整历史修复。
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OneClickRepairProgress {
    pub step: u8,
}

/// 一键修复的核心（不涉及实例锁）：切号会话修复 + 全部会话 deep 修复。
/// 调用方必须保证对应 Codex 实例已停止。
pub(crate) struct OneClickStoreRepairOutcome {
    pub session_count: usize,
    pub model_compatibility: CodexSessionModelCompatibilityRepairSummary,
    pub visibility: CodexSessionVisibilityRepairSummary,
    /// 修复失败但已跳过的项目；调用方仍可继续重开实例和完成同步。
    pub warnings: Vec<String>,
}

impl OneClickStoreRepairOutcome {
    pub(crate) fn include_switch_warning(&mut self, warning: Option<String>) {
        if let Some(warning) = warning {
            if !self.warnings.contains(&warning) {
                self.warnings.push(warning);
            }
        }
    }
}

/// 自动切换遵循用户设置；手动修复仍直接调用原来的修复函数。
pub(crate) fn repair_sessions_on_switch(
    session_store: &SessionStore,
    report_progress: &mut impl FnMut(u8),
    repair_sessions: bool,
) -> Result<OneClickStoreRepairOutcome, String> {
    if repair_sessions {
        one_click_repair_session_store_with_native_history(session_store, report_progress)
    } else {
        Ok(OneClickStoreRepairOutcome {
            session_count: 0,
            model_compatibility: Default::default(),
            visibility: Default::default(),
            warnings: Vec::new(),
        })
    }
}

pub(crate) fn one_click_repair_session_store(
    session_store: &SessionStore,
    report_progress: &mut impl FnMut(u8),
) -> Result<OneClickStoreRepairOutcome, String> {
    let _sqlite_backup_scope = session::SqliteBackupScope::enter();
    let mut warnings = Vec::new();
    if let Err(error) = session_store.preserve_account_scoped_local_projects() {
        warnings.push(format!("账号侧栏项目同步未完成：{error}"));
    }
    let target_provider = match session_store.read_target_provider() {
        Ok(provider) => provider,
        Err(error) => {
            warnings.push(format!("读取目标 Provider 失败，已跳过会话修复：{error}"));
            report_progress(1);
            report_progress(2);
            return Ok(OneClickStoreRepairOutcome {
                session_count: 0,
                model_compatibility: CodexSessionModelCompatibilityRepairSummary::default(),
                visibility: CodexSessionVisibilityRepairSummary::default(),
                warnings,
            });
        }
    };
    report_progress(1);
    let model_compatibility = match session_store.repair_model_compatibility(&target_provider) {
        Ok(summary) => summary,
        Err(error) => {
            warnings.push(format!("切号会话修复未完成，已继续下一阶段：{error}"));
            CodexSessionModelCompatibilityRepairSummary {
                target_provider: target_provider.clone(),
                ..Default::default()
            }
        }
    };
    warnings.extend(model_compatibility.warnings.iter().cloned());
    match session_store.preserve_images_before_restart() {
        Ok(image_warnings) => warnings.extend(image_warnings),
        Err(error) => warnings.push(format!("历史图片恢复未完成：{error}")),
    }
    report_progress(2);
    // No explicit selection means inspect every projection and reset only stale
    // or rewritten history. Passing every ID would force a complete rebuild even
    // for healthy sessions. Explicit single-session recovery keeps that behavior.
    let visibility = match session_store.repair_visibility_with_options(
        Some("deep"),
        Some(target_provider),
        None,
        None,
        None,
    ) {
        Ok(summary) => summary,
        Err(error) => {
            warnings.push(format!("完整历史修复未完成，已跳过并继续：{error}"));
            CodexSessionVisibilityRepairSummary::default()
        }
    };
    let session_count = visibility.scanned;
    warnings.extend(visibility.warnings.iter().cloned());
    Ok(OneClickStoreRepairOutcome {
        session_count,
        model_compatibility,
        visibility,
        warnings,
    })
}

/// 实例停止期间执行修复，并通过原生运行时重建缺失的分页显示索引。
pub(crate) fn one_click_repair_session_store_with_native_history(
    store: &SessionStore,
    report_progress: &mut impl FnMut(u8),
) -> Result<OneClickStoreRepairOutcome, String> {
    let mut outcome = one_click_repair_session_store(store, report_progress)?;
    // Model/image repair may already have cleared a projection before the
    // visibility phase; its reset count alone cannot tell whether one is missing.
    if let Err(error) = store.hydrate_missing_history_projections(None) {
        outcome
            .warnings
            .push(format!("分页历史重建未完成：{error}"));
    }
    Ok(outcome)
}

/// 把一键修复结果压成一行人类可读的摘要。
pub(crate) fn one_click_repair_message(outcome: &OneClickStoreRepairOutcome) -> String {
    let mut message = format!(
        "切号修复 {} 条会话、{} 个会话文件，修复消息与工具 ID {} 个，修复压缩元数据 {} 处，迁移协议上下文 {} 条（超限上下文摘录 {} 条），清理加密引用 {} 个；完整历史修复扫描 {} 条会话，校正 {} 个会话文件，重置 {} 条分页历史投影",
        outcome.model_compatibility.repaired_thread_count,
        outcome.model_compatibility.repaired_rollout_file_count,
        outcome.model_compatibility.repaired_item_id_count,
        outcome.model_compatibility.repaired_compaction_metadata_count,
        outcome.model_compatibility.rebuilt_protocol_context_count,
        outcome.model_compatibility.reduced_protocol_context_count,
        outcome.model_compatibility.removed_encrypted_reasoning_item_count
            + outcome.model_compatibility.removed_encrypted_compaction_item_count,
        outcome.visibility.scanned,
        outcome.visibility.changed_rollout_file_count,
        outcome.visibility.reset_history_projection_count
    );
    if !outcome.warnings.is_empty() {
        let examples = outcome
            .warnings
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("；");
        message.push_str(&format!(
            "；跳过 {} 项无法修复的内容：{}",
            outcome.warnings.len(),
            examples
        ));
        if outcome.warnings.len() > 3 {
            message.push_str("；其余错误已省略");
        }
    }
    message
}

pub(crate) fn one_click_repair_sessions_blocking(
    instance_id: Option<&str>,
    mut report_progress: impl FnMut(u8),
) -> Result<CodexSessionOneClickRepairSummary, String> {
    let instance_id = instance_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value != "__default__")
        .unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    report_progress(0);
    let ((instance_name, outcome), was_running) =
        instances::run_with_instance_stopped(&instance_id, |instance| {
            let session_store = SessionStore::new(PathBuf::from(&instance.codex_home));
            let outcome = one_click_repair_session_store_with_native_history(
                &session_store,
                &mut report_progress,
            )?;
            Ok((instance.name.clone(), outcome))
        })?;
    let message = format!("已完成一键修复：{}", one_click_repair_message(&outcome));
    let OneClickStoreRepairOutcome {
        session_count,
        model_compatibility,
        mut visibility,
        warnings,
    } = outcome;
    if let Some(item) = visibility.items.first_mut() {
        item.instance_id = instance_id.clone();
        item.instance_name = instance_name.clone();
        item.running = was_running;
    }
    Ok(CodexSessionOneClickRepairSummary {
        instance_id,
        instance_name,
        instance_was_running: was_running,
        session_count,
        model_compatibility,
        visibility,
        warnings,
        message,
    })
}

#[cfg(test)]
fn run_with_codex_desktop_restart<T, Stop, Action, Start>(
    stop: Stop,
    action: Action,
    start: Start,
) -> Result<T, String>
where
    Stop: FnOnce() -> Result<(), String>,
    Action: FnOnce() -> Result<T, String>,
    Start: FnOnce() -> Result<String, String>,
{
    stop()?;
    let action_result = action();
    let start_result = start();
    match (action_result, start_result) {
        (Ok(value), Ok(_)) => Ok(value),
        (Err(error), Ok(_)) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Err(action_error), Err(start_error)) => Err(format!(
            "{}；同时未能重新启动 ChatGPT/Codex：{}",
            action_error, start_error
        )),
    }
}

fn mark_visibility_desktop_reloaded(summary: &mut CodexSessionVisibilityRepairSummary) {
    summary.desktop_reload_required = false;
    summary.desktop_reload_performed = true;
    let pending_suffix = "；需要重载 ChatGPT/Codex 才会刷新当前侧栏";
    if let Some(message) = summary.message.strip_suffix(pending_suffix) {
        summary.message = format!("{}；已重启 ChatGPT/Codex 并重新加载侧栏", message);
    } else {
        summary
            .message
            .push_str("；已重启 ChatGPT/Codex 并重新加载侧栏");
    }
}

#[tauri::command]
fn get_codex_switcher_settings() -> Result<CodexSwitcherSettings, String> {
    let _settings_guard = lock_switcher_settings()?;
    let mut settings = read_switcher_settings()?;
    remap_settings_account_ids(
        &mut settings,
        &AccountStore::default().account_id_aliases()?,
    );
    Ok(settings)
}

fn remap_settings_account_ids(
    settings: &mut CodexSwitcherSettings,
    aliases: &std::collections::BTreeMap<String, String>,
) {
    for ids in [&mut settings.custom_order, &mut settings.pinned_account_ids] {
        let mut seen = HashSet::new();
        *ids = ids
            .iter()
            .map(|id| aliases.get(id).unwrap_or(id).clone())
            .filter(|id| seen.insert(id.clone()))
            .collect();
    }
}

fn reset_state_store() -> Result<reset::ResetStateStore, String> {
    Ok(reset::ResetStateStore::default()
        .with_account_id_aliases(AccountStore::default().account_id_aliases()?))
}

pub(crate) fn token_keeper_enabled() -> bool {
    read_switcher_settings()
        .map(|settings| settings.token_keeper_enabled)
        .unwrap_or(true)
}

#[tauri::command]
fn update_codex_switcher_settings(
    settings: CodexSwitcherSettings,
) -> Result<CodexSwitcherSettings, String> {
    let _settings_guard = lock_switcher_settings()?;
    settings.api_model_settings.validate()?;
    let settings = settings.normalized();
    write_switcher_settings(&settings)?;
    Ok(settings)
}

#[tauri::command]
fn get_codex_reset_state() -> Result<reset::ResetState, String> {
    reset_state_store()?.load()
}

#[tauri::command]
fn initialize_codex_reset_state() -> Result<reset::ResetState, String> {
    reset_state_store()?.initialize(chrono::Utc::now().timestamp_millis())
}

#[tauri::command]
fn create_codex_scheduled_reset(task: reset::ScheduledReset) -> Result<reset::ResetState, String> {
    reset_state_store()?.create_scheduled_reset(task, chrono::Utc::now().timestamp_millis())
}

#[tauri::command]
fn update_codex_scheduled_reset(
    schedule_id: String,
    scheduled_at: i64,
) -> Result<reset::ResetState, String> {
    reset_state_store()?.update_scheduled_reset(
        &schedule_id,
        scheduled_at,
        chrono::Utc::now().timestamp_millis(),
    )
}

#[tauri::command]
fn cancel_codex_scheduled_reset(
    schedule_id: String,
    occurred_at: i64,
    log_id: String,
) -> Result<reset::ResetState, String> {
    reset_state_store()?.cancel_scheduled_reset(&schedule_id, occurred_at, log_id)
}

#[tauri::command]
fn claim_codex_scheduled_reset(schedule_id: String) -> Result<reset::ResetClaim, String> {
    reset_state_store()?.claim_scheduled_reset(&schedule_id, chrono::Utc::now().timestamp_millis())
}

#[tauri::command]
fn finish_codex_scheduled_reset(
    schedule_id: String,
    occurred_at: i64,
    result: reset::ResetLogResult,
    error: Option<String>,
    log_id: String,
) -> Result<reset::ResetState, String> {
    reset_state_store()?.finish_scheduled_reset(&schedule_id, occurred_at, result, error, log_id)
}

#[tauri::command]
fn append_codex_reset_log(log: reset::ResetLog) -> Result<reset::ResetState, String> {
    reset_state_store()?.append_log(log)
}

#[tauri::command]
fn delete_codex_reset_log(log_id: String) -> Result<reset::ResetState, String> {
    reset_state_store()?.delete_log(&log_id)
}

#[tauri::command]
fn clear_codex_reset_logs() -> Result<reset::ResetState, String> {
    reset_state_store()?.clear_logs()
}

fn codex_config_file_path(codex_home: &Path, kind: CodexConfigFileKind) -> PathBuf {
    codex_home.join(kind.file_name())
}

fn read_codex_config_file_from(
    codex_home: &Path,
    kind: CodexConfigFileKind,
) -> Result<CodexConfigFileContent, String> {
    let path = codex_config_file_path(codex_home, kind);
    let exists = path.is_file();
    let content = if exists {
        std::fs::read_to_string(&path)
            .map_err(|error| format!("读取 Codex {} 失败: {}", kind.file_name(), error))?
    } else {
        kind.default_content().to_string()
    };
    Ok(CodexConfigFileContent {
        kind: kind.key().to_string(),
        name: kind.file_name().to_string(),
        path: path.to_string_lossy().to_string(),
        content,
        exists,
    })
}

fn parse_auth_json_object(content: &str) -> Result<Value, String> {
    let value = serde_json::from_str::<Value>(content)
        .map_err(|error| format!("auth.json JSON 格式错误: {}", error))?;
    if !value.is_object() {
        return Err("auth.json 顶层必须是 JSON 对象".to_string());
    }
    Ok(value)
}

fn validate_codex_config_content(kind: CodexConfigFileKind, content: &str) -> Result<(), String> {
    match kind {
        CodexConfigFileKind::AuthJson => {
            parse_auth_json_object(content)?;
        }
        CodexConfigFileKind::ConfigToml => {
            if !content.trim().is_empty() {
                content
                    .parse::<toml_edit::Document>()
                    .map_err(|error| format!("config.toml TOML 格式错误: {}", error))?;
            }
        }
    }
    Ok(())
}

fn format_codex_config_content(kind: CodexConfigFileKind, content: &str) -> Result<String, String> {
    match kind {
        CodexConfigFileKind::AuthJson => {
            let value = parse_auth_json_object(content)?;
            serde_json::to_string_pretty(&value)
                .map(|formatted| format!("{}\n", formatted))
                .map_err(|error| format!("格式化 auth.json 失败: {}", error))
        }
        CodexConfigFileKind::ConfigToml => {
            if content.trim().is_empty() {
                return Ok(String::new());
            }
            let document = content
                .parse::<toml_edit::Document>()
                .map_err(|error| format!("config.toml TOML 格式错误: {}", error))?;
            let formatted = document.to_string();
            Ok(if formatted.ends_with('\n') {
                formatted
            } else {
                format!("{}\n", formatted)
            })
        }
    }
}

fn read_file_snapshot(path: &Path) -> Result<Option<Vec<u8>>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    std::fs::read(path)
        .map(Some)
        .map_err(|error| format!("读取回滚快照失败 ({}): {}", path.display(), error))
}

fn restore_file_snapshot(path: &Path, snapshot: Option<&[u8]>) -> Result<(), String> {
    if let Some(content) = snapshot {
        return write_bytes_atomic(path, content);
    }
    if path.exists() {
        std::fs::remove_file(path)
            .map_err(|error| format!("移除新增配置失败 ({}): {}", path.display(), error))?;
    }
    Ok(())
}

fn rollback_file_on_error<T>(
    result: Result<T, String>,
    path: &Path,
    snapshot: Option<&[u8]>,
) -> Result<T, String> {
    match result {
        Ok(value) => Ok(value),
        Err(state_error) => match restore_file_snapshot(path, snapshot) {
            Ok(()) => Err(state_error),
            Err(rollback_error) => Err(format!(
                "{}；回滚 {} 失败: {}",
                state_error,
                path.display(),
                rollback_error
            )),
        },
    }
}

fn write_codex_config_file_to(
    codex_home: &Path,
    kind: CodexConfigFileKind,
    content: &str,
) -> Result<CodexConfigFileContent, String> {
    validate_codex_config_content(kind, content)?;
    std::fs::create_dir_all(codex_home)
        .map_err(|error| format!("创建 Codex 目录失败: {}", error))?;
    let path = codex_config_file_path(codex_home, kind);
    let backup_path = if path.is_file() {
        let backup_path = codex_config_backup_path(codex_home, kind);
        if let Some(parent) = backup_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("创建 Codex 配置备份目录失败: {}", error))?;
        }
        std::fs::copy(&path, &backup_path).map_err(|error| {
            format!(
                "备份 Codex {} 失败 ({}): {}",
                kind.file_name(),
                backup_path.display(),
                error
            )
        })?;
        Some(backup_path)
    } else {
        None
    };
    if let Err(error) = write_bytes_atomic(&path, content.as_bytes()) {
        if let Some(backup_path) = backup_path {
            let _ = std::fs::copy(backup_path, &path);
        }
        return Err(format!("保存 Codex {} 失败: {}", kind.file_name(), error));
    }
    read_codex_config_file_from(codex_home, kind)
}

#[cfg(target_os = "macos")]
const DEFAULT_CODEX_CONFIG_TEMPLATE: &str = include_str!("../resources/default-codex-config.toml");

#[cfg(not(target_os = "macos"))]
const DEFAULT_CODEX_CONFIG_TEMPLATE: &str = "model_provider = \"openai\"\n";

fn default_codex_config_content(codex_home: &Path) -> Result<String, String> {
    let escaped_codex_home = codex_home
        .to_string_lossy()
        .replace('\\', "/")
        .replace('"', "\\\"");
    let content = DEFAULT_CODEX_CONFIG_TEMPLATE.replace("__CODEX_HOME__", &escaped_codex_home);
    validate_codex_config_content(CodexConfigFileKind::ConfigToml, &content)?;
    Ok(content)
}

fn reset_codex_config_toml_in(codex_home: &Path) -> Result<CodexConfigFileContent, String> {
    reset_codex_config_toml_with_session_options(codex_home, true)
}

fn reset_codex_config_toml_with_session_options(
    codex_home: &Path,
    repair_sessions: bool,
) -> Result<CodexConfigFileContent, String> {
    let content = default_codex_config_content(codex_home)?;
    // Keep old generated artifacts as backups, but do not allow an old Engine
    // restore journal/profile to resurrect the routing after this explicit reset.
    for name in ["opencodex-journal.json", "opencodex.config.toml"] {
        let path = codex_home.join(name);
        if path.exists() {
            std::fs::rename(
                &path,
                codex_home.join(format!("{name}.reset-{:016x}.bak", rand::random::<u64>())),
            )
            .map_err(|e| format!("备份 OpenCodex 接入设置失败：{e}"))?;
        }
    }
    let restored =
        write_codex_config_file_to(codex_home, CodexConfigFileKind::ConfigToml, &content)?;
    if repair_sessions {
        session::SessionStore::new(codex_home.to_path_buf()).repair_missing_opencodex_provider()?;
    }
    Ok(restored)
}

fn delete_codex_config_toml_from(codex_home: &Path) -> Result<bool, String> {
    let path = codex_home.join("config.toml");
    if !path.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&path).map_err(|error| {
        format!(
            "删除 Codex config.toml 失败 ({}): {}",
            path.display(),
            error
        )
    })?;
    Ok(true)
}

#[tauri::command]
fn read_codex_config_file(
    file_kind: String,
    instance_id: Option<String>,
) -> Result<CodexConfigFileContent, String> {
    let kind = CodexConfigFileKind::parse(&file_kind)?;
    let codex_home = instances::codex_home_for(instance_id.as_deref())?;
    read_codex_config_file_from(&codex_home, kind)
}

#[tauri::command]
fn format_codex_config_file(file_kind: String, content: String) -> Result<String, String> {
    let kind = CodexConfigFileKind::parse(&file_kind)?;
    format_codex_config_content(kind, &content)
}

#[tauri::command]
fn write_codex_config_file(
    file_kind: String,
    content: String,
    instance_id: Option<String>,
) -> Result<CodexConfigFileContent, String> {
    let kind = CodexConfigFileKind::parse(&file_kind)?;
    let instance_id = instance_id.unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    let codex_home = instances::codex_home_for(Some(&instance_id))?;
    let path = codex_config_file_path(&codex_home, kind);
    let snapshot = (kind == CodexConfigFileKind::ConfigToml)
        .then(|| read_file_snapshot(&path))
        .transpose()?
        .flatten();
    let written = write_codex_config_file_to(&codex_home, kind, &content)?;
    if kind == CodexConfigFileKind::ConfigToml {
        rollback_file_on_error(
            AccountStore::new_for_instance(
                switcher_account_dir(),
                codex_home.clone(),
                &instance_id,
            )
            .release_current_api_key_default_model(),
            &path,
            snapshot.as_deref(),
        )?;
    }
    Ok(written)
}

#[tauri::command]
async fn reset_codex_config_toml(
    backend: tauri::State<'_, Arc<opencodex::OpenCodexBackend>>,
    instance_id: Option<String>,
) -> Result<CodexConfigFileContent, String> {
    let instance_id = instance_id.unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    let backend = backend.inner().for_instance(Some(&instance_id))?;
    tauri::async_runtime::spawn_blocking(move || backend.reset_instance_config(&instance_id))
        .await
        .map_err(|e| format!("重置配置任务失败：{e}"))?
}

#[tauri::command]
async fn delete_codex_instance(
    backend: tauri::State<'_, Arc<opencodex::OpenCodexBackend>>,
    instance_id: String,
) -> Result<instances::DeleteCodexInstanceResult, String> {
    let backend = Arc::clone(backend.inner());
    tauri::async_runtime::spawn_blocking(move || backend.delete_instance(&instance_id))
        .await
        .map_err(|e| format!("删除实例任务失败：{e}"))?
}

pub(crate) fn reset_codex_config_for_instance(
    instance_id: &str,
) -> Result<CodexConfigFileContent, String> {
    reset_codex_config_for_switch(instance_id, true)
}

pub(crate) fn reset_codex_config_for_switch(
    instance_id: &str,
    repair_sessions: bool,
) -> Result<CodexConfigFileContent, String> {
    let codex_home = instances::codex_home_for(Some(instance_id))?;
    let path = codex_home.join("config.toml");
    let snapshot = read_file_snapshot(&path)?;
    let restored = reset_codex_config_toml_with_session_options(&codex_home, repair_sessions)?;
    rollback_file_on_error(
        AccountStore::new_for_instance(switcher_account_dir(), codex_home.clone(), instance_id)
            .release_current_api_key_default_model(),
        &path,
        snapshot.as_deref(),
    )?;
    Ok(restored)
}

#[tauri::command]
fn delete_codex_config_toml(instance_id: Option<String>) -> Result<bool, String> {
    let instance_id = instance_id.unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    let codex_home = instances::codex_home_for(Some(&instance_id))?;
    let path = codex_home.join("config.toml");
    let snapshot = read_file_snapshot(&path)?;
    let deleted = delete_codex_config_toml_from(&codex_home)?;
    rollback_file_on_error(
        AccountStore::new_for_instance(switcher_account_dir(), codex_home.clone(), &instance_id)
            .release_current_api_key_default_model(),
        &path,
        snapshot.as_deref(),
    )?;
    Ok(deleted)
}

#[tauri::command]
async fn codex_get_usage_dashboard(
    start_date: Option<i64>,
    end_date: Option<i64>,
    page: Option<usize>,
    page_size: Option<usize>,
    refresh: Option<bool>,
    instance_id: Option<String>,
    all_instances: Option<bool>,
) -> Result<CodexUsageDashboard, String> {
    tauri::async_runtime::spawn_blocking(move || {
        usage::get_codex_usage_dashboard(
            start_date,
            end_date,
            page,
            page_size,
            refresh,
            instance_id,
            all_instances,
        )
    })
    .await
    .map_err(|error| format!("统计任务执行失败: {}", error))?
}

#[tauri::command]
async fn codex_get_usage_activity(
    refresh: Option<bool>,
    instance_id: Option<String>,
    all_instances: Option<bool>,
) -> Result<CodexUsageActivity, String> {
    tauri::async_runtime::spawn_blocking(move || {
        usage::get_codex_usage_activity(refresh, instance_id, all_instances)
    })
    .await
    .map_err(|error| format!("活动统计任务执行失败: {}", error))?
}

#[tauri::command]
fn codex_list_model_pricing() -> Result<Vec<CodexUsagePricing>, String> {
    usage::list_model_pricing()
}

#[tauri::command]
fn codex_update_model_pricing(pricing: CodexUsagePricing) -> Result<(), String> {
    usage::update_model_pricing(pricing)
}

#[tauri::command]
fn codex_delete_model_pricing(model_id: String) -> Result<(), String> {
    usage::delete_model_pricing(&model_id)
}

#[tauri::command]
fn codex_reset_model_pricing() -> Result<Vec<CodexUsagePricing>, String> {
    usage::reset_model_pricing()
}

#[tauri::command]
fn codex_get_pricing_config() -> Result<Vec<CodexUsagePricingConfig>, String> {
    usage::get_pricing_config()
}

#[tauri::command]
fn codex_update_pricing_config(
    configs: Vec<CodexUsagePricingConfig>,
) -> Result<Vec<CodexUsagePricingConfig>, String> {
    usage::update_pricing_config(configs)
}

#[tauri::command]
fn get_codex_switcher_paths(instance_id: Option<String>) -> Result<CodexSwitcherPaths, String> {
    ensure_switcher_data_dirs()?;
    let codex_home = instances::codex_home_for(instance_id.as_deref())?;
    let app_dir = switcher_data_dir();
    let account_dir = switcher_account_dir();
    let session_dir = switcher_session_dir();
    let statistics_dir = switcher_statistics_dir();
    let data_dir = switcher_config_data_dir();
    let backup_dir = switcher_backup_dir();
    Ok(CodexSwitcherPaths {
        app_dir: app_dir.to_string_lossy().to_string(),
        accounts_json: account_dir
            .join("accounts.json")
            .to_string_lossy()
            .to_string(),
        settings_json: data_dir.join("settings.json").to_string_lossy().to_string(),
        backup_dir: backup_dir.to_string_lossy().to_string(),
        account_dir: account_dir.to_string_lossy().to_string(),
        session_dir: session_dir.to_string_lossy().to_string(),
        statistics_dir: statistics_dir.to_string_lossy().to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        codex_home: codex_home.to_string_lossy().to_string(),
    })
}

#[tauri::command]
fn export_codex_switcher_backup(app_handle: AppHandle) -> Result<CodexSwitcherBackupFile, String> {
    export_codex_switcher_backup_with_progress(&app_handle, |_, _| {})
}

#[tauri::command]
fn start_codex_switcher_backup(app_handle: AppHandle, task_id: String) -> Result<String, String> {
    let task_id = task_id.trim().to_string();
    if task_id.is_empty() {
        return Err("备份任务 ID 不能为空".to_string());
    }
    let emit_task_id = task_id.clone();
    thread::spawn(move || {
        emit_backup_progress(
            &app_handle,
            &emit_task_id,
            "running",
            1,
            "正在准备备份任务...",
            None,
        );
        let result =
            export_codex_switcher_backup_with_progress(&app_handle, |progress, message| {
                emit_backup_progress(
                    &app_handle,
                    &emit_task_id,
                    "running",
                    progress,
                    message,
                    None,
                );
            });
        match result {
            Ok(backup_file) => emit_backup_progress(
                &app_handle,
                &emit_task_id,
                "completed",
                100,
                "备份完成",
                Some(backup_file),
            ),
            Err(error) => {
                emit_backup_progress(&app_handle, &emit_task_id, "failed", 100, &error, None)
            }
        }
    });
    Ok(task_id)
}

#[tauri::command]
fn start_codex_switcher_session_backup(
    app_handle: AppHandle,
    task_id: String,
    instance_id: Option<String>,
) -> Result<String, String> {
    let task_id = task_id.trim().to_string();
    if task_id.is_empty() {
        return Err("备份任务 ID 不能为空".to_string());
    }
    let source_instance = instances::resolve_instance(
        instance_id
            .as_deref()
            .unwrap_or(instances::DEFAULT_INSTANCE_ID),
    )?;
    let emit_task_id = task_id.clone();
    thread::spawn(move || {
        emit_backup_progress(
            &app_handle,
            &emit_task_id,
            "running",
            1,
            "正在准备会话备份任务...",
            None,
        );
        let result = export_codex_switcher_session_backup_with_progress(
            &source_instance,
            |progress, message| {
                emit_backup_progress(
                    &app_handle,
                    &emit_task_id,
                    "running",
                    progress,
                    message,
                    None,
                );
            },
        );
        match result {
            Ok(backup_file) => emit_backup_progress(
                &app_handle,
                &emit_task_id,
                "completed",
                100,
                "会话备份完成",
                Some(backup_file),
            ),
            Err(error) => {
                emit_backup_progress(&app_handle, &emit_task_id, "failed", 100, &error, None)
            }
        }
    });
    Ok(task_id)
}

fn emit_backup_progress(
    app_handle: &AppHandle,
    task_id: &str,
    status: &str,
    progress: u8,
    message: &str,
    backup_file: Option<CodexSwitcherBackupFile>,
) {
    let _ = app_handle.emit(
        "codex-switcher-backup-progress",
        CodexSwitcherBackupProgressEvent {
            task_id: task_id.to_string(),
            status: status.to_string(),
            progress: progress.min(100),
            message: message.to_string(),
            backup_file,
        },
    );
}

fn with_switcher_data_maintenance<T>(
    app_handle: &AppHandle,
    operation: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let runtime = app_handle.state::<push::PushRuntimeState>();
    // Backup and restore must acquire shared data locks in this single order.
    let _run_guard = push::begin_run(&runtime)?;
    let _push_settings_guard = push::lock_settings(&runtime)?;
    let _settings_guard = lock_switcher_settings()?;
    let _account_guard = account::lock_account_database_mutation()?;
    let _push_database_guard = push::lock_push_database()?;
    let _usage_guard = usage::lock_usage_data()?;
    push::checkpoint_push_database_for_backup()?;
    usage::checkpoint_usage_database_for_backup()?;
    operation()
}

fn export_codex_switcher_backup_with_progress<F>(
    app_handle: &AppHandle,
    mut progress: F,
) -> Result<CodexSwitcherBackupFile, String>
where
    F: FnMut(u8, &str),
{
    with_switcher_data_maintenance(app_handle, || {
        progress(5, "正在读取账号、设置与会话信息...");
        let codex_session_summary = codex_session_backup_summary(&default_codex_home());
        let statistics_summary = switcher_statistics_backup_summary();
        let backup = serde_json::json!({
            "app": "Codex Switcher",
            "version": 2,
            "exportedAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "accounts": AccountStore::default().list_accounts_while_locked()?,
            "currentAccount": get_current_codex_account()?,
            "settings": read_switcher_settings()?,
            "codexSessions": codex_session_summary,
            "codexSessionsScope": {
                "instanceId": instances::DEFAULT_INSTANCE_ID,
                "instanceName": "系统默认实例",
                "includesManagedInstances": false,
            },
            "statistics": statistics_summary,
        });
        progress(15, "正在生成备份清单...");
        let content = serde_json::to_string_pretty(&backup)
            .map_err(|error| format!("序列化备份失败: {}", error))?;
        let backup_dir = switcher_backup_dir();
        std::fs::create_dir_all(&backup_dir)
            .map_err(|error| format!("创建备份目录失败: {}", error))?;
        let filename = format!(
            "codex-switcher-backup-{}.zip",
            app_time::AppTimeZone::current()
                .now()
                .format("%Y%m%d-%H%M%S-%3f")
        );
        let backup_path = backup_dir.join(filename);
        write_switcher_backup_zip(&backup_path, &content, &mut progress)?;
        progress(98, "正在刷新备份文件信息...");
        backup_file_info(&backup_path)
    })
}

fn export_codex_switcher_session_backup_with_progress<F>(
    source_instance: &instances::CodexInstance,
    mut progress: F,
) -> Result<CodexSwitcherBackupFile, String>
where
    F: FnMut(u8, &str),
{
    let codex_home = Path::new(&source_instance.codex_home);
    progress(5, "正在读取 Codex 会话信息...");
    let backup = serde_json::json!({
        "app": "Codex Switcher",
        "kind": "codexSessions",
        "version": 1,
        "backupMode": "manual",
        "exportedAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "sourceInstance": {
            "id": source_instance.id,
            "name": source_instance.name,
            "isDefault": source_instance.is_default,
        },
        "codexSessions": codex_session_backup_summary(codex_home),
    });
    progress(15, "正在生成会话备份清单...");
    let content = serde_json::to_string_pretty(&backup)
        .map_err(|error| format!("序列化会话备份失败: {}", error))?;
    let backup_dir = switcher_session_dir();
    std::fs::create_dir_all(&backup_dir)
        .map_err(|error| format!("创建会话备份目录失败: {}", error))?;
    let filename = format!(
        "codex-session-backup-{}-{}.zip",
        source_instance.id,
        app_time::AppTimeZone::current()
            .now()
            .format("%Y%m%d-%H%M%S-%3f")
    );
    let backup_path = backup_dir.join(filename);
    write_session_backup_zip(&backup_path, &content, codex_home, &mut progress)?;
    progress(98, "正在刷新会话备份文件信息...");
    Ok(enrich_session_backup_file_info(backup_file_info(
        &backup_path,
    )?))
}

#[tauri::command]
fn list_codex_switcher_backups() -> Result<Vec<CodexSwitcherBackupFile>, String> {
    list_backup_files_in_dir(&switcher_backup_dir(), "备份")
}

#[tauri::command]
fn list_codex_switcher_session_backups() -> Result<Vec<CodexSwitcherBackupFile>, String> {
    Ok(
        list_backup_files_in_dir(&switcher_session_dir(), "会话备份")?
            .into_iter()
            .map(enrich_session_backup_file_info)
            .collect(),
    )
}

fn list_backup_files_in_dir(
    backup_dir: &Path,
    label: &str,
) -> Result<Vec<CodexSwitcherBackupFile>, String> {
    std::fs::create_dir_all(backup_dir)
        .map_err(|error| format!("创建{}目录失败: {}", label, error))?;
    let mut backups = Vec::new();
    for entry in std::fs::read_dir(backup_dir)
        .map_err(|error| format!("读取{}目录失败: {}", label, error))?
    {
        let path = entry
            .map_err(|error| format!("读取备份文件失败: {}", error))?
            .path();
        if path.extension().and_then(|value| value.to_str()) != Some("zip") {
            continue;
        }
        backups.push(backup_file_info(&path)?);
    }
    backups.sort_by(|left, right| right.created_at.cmp(&left.created_at));
    Ok(backups)
}

#[tauri::command]
fn restore_codex_switcher_backup(
    app_handle: AppHandle,
    backup_path: String,
) -> Result<Vec<CodexAccount>, String> {
    let path = validate_backup_zip_path(&backup_path)?;
    let file = std::fs::File::open(path).map_err(|error| format!("打开备份失败: {}", error))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("读取 ZIP 备份失败: {}", error))?;
    let mut backup_json = String::new();
    archive
        .by_name("backup.json")
        .map_err(|error| format!("备份中缺少 backup.json: {}", error))?
        .read_to_string(&mut backup_json)
        .map_err(|error| format!("读取备份 JSON 失败: {}", error))?;
    let backup_value: Value = serde_json::from_str(&backup_json)
        .map_err(|error| format!("备份 JSON 解析失败: {}", error))?;
    let restored_settings = backup_value
        .get("settings")
        .cloned()
        .and_then(|value| serde_json::from_value::<CodexSwitcherSettings>(value).ok());
    let accounts_value = backup_value
        .get("accounts")
        .cloned()
        .unwrap_or_else(|| backup_value.clone());
    let accounts_json = serde_json::to_string(&accounts_value)
        .map_err(|error| format!("备份账号解析失败: {}", error))?;
    let mut prepared =
        prepare_backup_archive_files_with(&mut archive, backup_entry_restore_target)?;
    validate_prepared_switcher_backup(&mut prepared)?;
    let restores_account_database = prepared
        .entries
        .iter()
        .any(|entry| entry.target == switcher_account_dir().join("accounts.json"));

    with_switcher_data_maintenance(&app_handle, || {
        remove_restored_database_sidecars(&prepared)?;
        apply_prepared_backup_archive(&prepared)?;
        if let Some(settings) = restored_settings.as_ref() {
            write_switcher_settings(settings)?;
        }
        let store = AccountStore::default();
        if restores_account_database {
            store.list_accounts_while_locked()
        } else {
            store.import_from_json_while_locked(&accounts_json)
        }
    })
}

#[tauri::command]
fn restore_codex_switcher_session_backup(
    backup_path: String,
    instance_id: Option<String>,
) -> Result<CodexSessionRestoreResult, String> {
    let path = validate_session_backup_zip_path(&backup_path)
        .or_else(|_| validate_backup_zip_path(&backup_path))?;
    let instance_id = instance_id.unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    let mut result = instances::run_with_instance_restarted(&instance_id, |target_instance| {
        restore_codex_switcher_session_backup_to(&path, Path::new(&target_instance.codex_home))
    })?;
    if let Some(visibility) = result.visibility.as_mut() {
        mark_visibility_desktop_reloaded(visibility);
    }
    Ok(result)
}

fn restore_codex_switcher_session_backup_to(
    path: &Path,
    codex_home: &Path,
) -> Result<CodexSessionRestoreResult, String> {
    let file = std::fs::File::open(path).map_err(|error| format!("打开备份失败: {}", error))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("读取 ZIP 备份失败: {}", error))?;
    let prepared = prepare_backup_archive_files_with(&mut archive, |name| {
        backup_session_entry_restore_target_for(codex_home, name)
    })?;
    apply_prepared_backup_archive(&prepared)?;
    let store = SessionStore::new(codex_home.to_path_buf());
    match store.repair_visibility_with_options(Some("quick"), None, None, None, None) {
        Ok(visibility) => {
            let warning = if visibility.reset_history_projection_count > 0 {
                store
                    .hydrate_missing_history_projections(None)
                    .err()
                    .map(|error| format!("会话文件已恢复，但分页历史重建未完成：{error}"))
            } else {
                None
            };
            Ok(CodexSessionRestoreResult {
                restored: true,
                visibility_repaired: visibility.remaining_invisible_session_count == 0
                    && warning.is_none(),
                visibility: Some(visibility),
                warning,
            })
        }
        Err(error) => Ok(CodexSessionRestoreResult {
            restored: true,
            visibility_repaired: false,
            visibility: None,
            warning: Some(format!(
                "会话文件已恢复，但自动修复 Codex 列表失败：{}。请点击“修复可见性”重试",
                error
            )),
        }),
    }
}

#[tauri::command]
fn delete_codex_switcher_backup(backup_path: String) -> Result<(), String> {
    let path = validate_backup_zip_path(&backup_path)?;
    std::fs::remove_file(&path).map_err(|error| format!("删除备份失败: {}", error))?;
    Ok(())
}

#[tauri::command]
fn import_codex_switcher_backup(json_content: String) -> Result<Vec<CodexAccount>, String> {
    let value: Value = serde_json::from_str(&json_content)
        .map_err(|error| format!("备份 JSON 解析失败: {}", error))?;
    if let Some(settings_value) = value.get("settings") {
        if let Ok(settings) =
            serde_json::from_value::<CodexSwitcherSettings>(settings_value.clone())
        {
            let _settings_guard = lock_switcher_settings()?;
            write_switcher_settings(&settings)?;
        }
    }
    let accounts_value = value.get("accounts").cloned().unwrap_or(value);
    import_codex_from_json(
        serde_json::to_string(&accounts_value)
            .map_err(|error| format!("备份账号解析失败: {}", error))?,
    )
}

#[tauri::command]
async fn refresh_codex_quota(
    account_id: String,
    force_subscription_refresh: Option<bool>,
) -> Result<CodexAccount, String> {
    match fetch_codex_quota(&account_id, force_subscription_refresh.unwrap_or(false)).await {
        Ok(quota) => AccountStore::default().update_account_quota(&account_id, quota),
        Err(error) => {
            let _ = AccountStore::default().update_account_quota_error(&account_id, error.clone());
            Err(error)
        }
    }
}

#[tauri::command]
async fn refresh_all_codex_quotas() -> Result<i32, String> {
    let accounts = AccountStore::default().list_accounts()?;
    let mut count = 0;
    for account in accounts {
        if account.auth_mode.as_deref() == Some("apikey")
            || account
                .openai_api_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
        {
            continue;
        }
        match fetch_codex_quota(&account.id, true).await {
            Ok(quota) => {
                if AccountStore::default()
                    .update_account_quota(&account.id, quota)
                    .is_ok()
                {
                    count += 1;
                }
            }
            Err(error) => {
                let _ = AccountStore::default().update_account_quota_error(&account.id, error);
            }
        }
    }
    Ok(count)
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct CodexResetCreditConsumeResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quota_refresh_error: Option<String>,
}

fn reset_credit_consume_result<T>(
    quota_refresh_result: Result<T, String>,
) -> CodexResetCreditConsumeResult {
    CodexResetCreditConsumeResult {
        quota_refresh_error: quota_refresh_result.err(),
    }
}

#[tauri::command]
async fn consume_codex_reset_credit(
    account_id: String,
) -> Result<CodexResetCreditConsumeResult, String> {
    let source = refreshed_quota_source_account(&account_id).await?;
    let access_token = source.tokens.access_token.trim();
    if access_token.is_empty() {
        return Err("OAuth access_token 为空，无法重置额度".to_string());
    }
    let redeem_request_id = format!(
        "{}-{}",
        chrono::Utc::now().timestamp_millis(),
        rand::thread_rng().gen::<u64>()
    );
    let response = reqwest::Client::new()
        .post("https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume")
        .bearer_auth(access_token)
        .header("OpenAI-Beta", "codex-1")
        .header("Referer", "https://chatgpt.com/")
        .header("User-Agent", "Mozilla/5.0")
        .json(&serde_json::json!({ "redeem_request_id": redeem_request_id }))
        .send()
        .await
        .map_err(|error| format!("请求重置额度失败: {}", error))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("读取重置额度响应失败: {}", error))?;
    if !status.is_success() {
        return Err(format!(
            "重置额度接口返回 {}: {}",
            status,
            compact_http_body(&body)
        ));
    }
    Ok(reset_credit_consume_result(
        refresh_codex_quota(account_id, Some(false)).await,
    ))
}

#[tauri::command]
async fn codex_list_sessions_across_instances(
    title_query: Option<String>,
    content_query: Option<String>,
    instance_id: Option<String>,
) -> Result<Vec<CodexSessionRecord>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        session_store_for_instance(instance_id.as_deref())?
            .list_sessions(title_query, content_query)
    })
    .await
    .map_err(|error| format!("加载会话任务失败: {error}"))?
}

#[tauri::command]
async fn codex_get_session_token_stats_across_instances(
    session_ids: Vec<String>,
    instance_id: Option<String>,
) -> Result<Vec<CodexSessionTokenStats>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        session_store_for_instance(instance_id.as_deref())?.token_stats(&session_ids)
    })
    .await
    .map_err(|error| format!("统计会话 token 任务失败: {error}"))?
}

#[tauri::command]
async fn codex_list_session_content(
    session_id: String,
    cursor: Option<u64>,
    limit: Option<usize>,
    direction: Option<String>,
    instance_id: Option<String>,
) -> Result<CodexSessionContentPage, String> {
    tauri::async_runtime::spawn_blocking(move || {
        session_store_for_instance(instance_id.as_deref())?.list_session_content(
            &session_id,
            cursor,
            limit,
            direction.as_deref(),
        )
    })
    .await
    .map_err(|error| format!("读取会话内容任务失败: {error}"))?
}

#[tauri::command]
async fn codex_export_session_markdown(
    session_id: String,
    title: String,
    instance_id: Option<String>,
) -> Result<session::MarkdownExportResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let directory = export_file::session_export_directory()?;
        session_store_for_instance(instance_id.as_deref())?.export_markdown(
            &session_id,
            &title,
            &directory,
        )
    })
    .await
    .map_err(|error| format!("导出 Markdown 任务失败: {error}"))?
}

#[tauri::command]
async fn codex_get_session_asset(
    session_id: String,
    asset_id: String,
    instance_id: Option<String>,
) -> Result<CodexSessionAsset, String> {
    tauri::async_runtime::spawn_blocking(move || {
        session_store_for_instance(instance_id.as_deref())?
            .get_session_asset(&session_id, &asset_id)
    })
    .await
    .map_err(|error| format!("读取会话附件任务失败: {error}"))?
}

#[tauri::command]
fn codex_delete_session_turn(
    session_id: String,
    turn_id: String,
    instance_id: Option<String>,
) -> Result<CodexSessionTurnMutationResult, String> {
    session_store_for_instance(instance_id.as_deref())?.delete_session_turn(&session_id, &turn_id)
}

#[tauri::command]
fn codex_delete_session_messages(
    session_id: String,
    turn_id: String,
    message_ids: Vec<String>,
    instance_id: Option<String>,
) -> Result<CodexSessionMessageMutationResult, String> {
    session_store_for_instance(instance_id.as_deref())?.delete_session_messages(
        &session_id,
        &turn_id,
        &message_ids,
    )
}

#[tauri::command]
fn codex_restore_session_turn_backup(
    session_id: String,
    backup_id: String,
    instance_id: Option<String>,
) -> Result<CodexSessionMutationResult, String> {
    session_store_for_instance(instance_id.as_deref())?
        .restore_session_turn_backup(&session_id, &backup_id)
}

#[tauri::command]
fn codex_move_sessions_to_trash_across_instances(
    session_ids: Vec<String>,
    instance_id: Option<String>,
) -> Result<CodexSessionTrashSummary, String> {
    session_store_for_instance(instance_id.as_deref())?.move_to_trash(&session_ids)
}

#[tauri::command]
fn codex_list_trashed_sessions_across_instances(
    instance_id: Option<String>,
) -> Result<Vec<CodexTrashedSessionRecord>, String> {
    let instance_id = instance_id.unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    let instance = instances::resolve_instance(&instance_id)?;
    let store = SessionStore::new(PathBuf::from(&instance.codex_home));
    let trashed = store.list_trashed()?;
    let trashed_ids = trashed
        .iter()
        .map(|session| session.id.clone())
        .collect::<Vec<_>>();
    if !store.codex_indexes_contain_visible_sessions(&trashed_ids)? {
        return Ok(trashed);
    }
    if instance.running {
        instances::run_with_instance_restarted(&instance_id, |instance| {
            let store = SessionStore::new(PathBuf::from(&instance.codex_home));
            store.hide_sessions_from_codex_indexes(&trashed_ids)?;
            store.list_trashed()
        })
    } else {
        store.hide_sessions_from_codex_indexes(&trashed_ids)?;
        Ok(trashed)
    }
}

#[tauri::command]
fn codex_restore_sessions_from_trash_across_instances(
    session_ids: Vec<String>,
    instance_id: Option<String>,
) -> Result<CodexSessionTrashSummary, String> {
    let instance_id = instance_id.unwrap_or_else(|| instances::DEFAULT_INSTANCE_ID.to_string());
    instances::run_with_instance_restarted(&instance_id, |instance| {
        SessionStore::new(PathBuf::from(&instance.codex_home)).restore_from_trash(&session_ids)
    })
}

/// 永久删除回收站中的会话。这些会话已从 Codex 索引移除，无需重启实例。
#[tauri::command]
fn codex_purge_sessions_from_trash_across_instances(
    session_ids: Vec<String>,
    instance_id: Option<String>,
) -> Result<CodexSessionTrashSummary, String> {
    session_store_for_instance(instance_id.as_deref())?.purge_from_trash(&session_ids)
}

#[tauri::command]
fn codex_copy_session_history_across_instances(
    source_session_id: String,
    copy_suffix: String,
    target_project_path: String,
    source_instance_id: String,
    target_instance_id: String,
) -> Result<CodexSessionMutationResult, String> {
    instances::run_with_instance_restarted(&target_instance_id, |target_instance| {
        let target_store = SessionStore::new(PathBuf::from(&target_instance.codex_home));
        let source_store = if source_instance_id == target_instance_id {
            SessionStore::new(PathBuf::from(&target_instance.codex_home))
        } else {
            session_store_for_instance(Some(&source_instance_id))?
        };
        source_store.copy_session_to_store(
            &target_store,
            &source_session_id,
            &copy_suffix,
            &target_project_path,
        )
    })
}

#[tauri::command]
fn codex_rename_session_across_instances(
    session_id: String,
    title: String,
    instance_id: Option<String>,
) -> Result<CodexSessionMutationResult, String> {
    session_store_for_instance(instance_id.as_deref())?.rename_session(&session_id, &title)
}

#[tauri::command]
fn codex_update_session_working_directory_across_instances(
    session_id: String,
    project_path: String,
    instance_id: Option<String>,
) -> Result<CodexSessionMutationResult, String> {
    session_store_for_instance(instance_id.as_deref())?
        .update_session_working_directory(&session_id, &project_path)
}

fn session_store_for_instance(instance_id: Option<&str>) -> Result<SessionStore, String> {
    Ok(SessionStore::new(instances::codex_home_for(instance_id)?))
}

#[tauri::command]
async fn codex_repair_session_visibility_across_instances(
    mode: Option<String>,
    run_id: Option<String>,
    target_provider: Option<String>,
    target_instance_id: Option<String>,
    repair_instance_ids: Option<Vec<String>>,
    session_ids: Option<Vec<String>>,
) -> Result<CodexSessionVisibilityRepairSummary, String> {
    tauri::async_runtime::spawn_blocking(move || {
        repair_session_visibility_across_instances_impl(
            mode,
            run_id,
            target_provider,
            target_instance_id,
            repair_instance_ids,
            session_ids,
        )
    })
    .await
    .map_err(|error| format!("恢复完整会话任务失败：{error}"))?
}

fn repair_session_visibility_across_instances_impl(
    mode: Option<String>,
    run_id: Option<String>,
    target_provider: Option<String>,
    target_instance_id: Option<String>,
    repair_instance_ids: Option<Vec<String>>,
    session_ids: Option<Vec<String>>,
) -> Result<CodexSessionVisibilityRepairSummary, String> {
    let _ = run_id;
    let available_instances = instances::list_codex_instances()?;
    let normalize_id = |value: &str| {
        if value.trim().is_empty() || value == "__default__" {
            instances::DEFAULT_INSTANCE_ID.to_string()
        } else {
            value.trim().to_string()
        }
    };
    let normalized_target_id = target_instance_id.as_deref().map(&normalize_id);
    let mut requested_ids = if let Some(ids) = repair_instance_ids {
        ids.into_iter()
            .map(|id| normalize_id(&id))
            .collect::<Vec<_>>()
    } else if target_instance_id.is_some() {
        available_instances
            .iter()
            .map(|instance| instance.id.clone())
            .collect::<Vec<_>>()
    } else {
        vec![instances::DEFAULT_INSTANCE_ID.to_string()]
    };
    requested_ids.retain(|id| !id.is_empty());
    requested_ids.sort();
    requested_ids.dedup();
    if requested_ids.is_empty() {
        return Err("没有选择需要修复的 Codex 实例".to_string());
    }
    if mode
        .as_deref()
        .is_some_and(|value| value.eq_ignore_ascii_case("context"))
        && (requested_ids.len() != 1
            || session_ids
                .as_ref()
                .is_none_or(|ids| ids.len() != 1 || ids[0].trim().is_empty()))
    {
        return Err("恢复超限上下文必须明确选择一个实例中的一条会话".to_string());
    }

    let mut combined: Option<CodexSessionVisibilityRepairSummary> = None;
    for instance_id in requested_ids {
        let instance = available_instances
            .iter()
            .find(|instance| instance.id == instance_id)
            .ok_or_else(|| format!("Codex 实例不存在: {instance_id}"))?;
        let provider = (normalized_target_id.as_deref() == Some(instance_id.as_str()))
            .then(|| target_provider.clone())
            .flatten();
        let instance_name = instance.name.clone();
        let was_running = instance.running;
        let selected_session_ids = session_ids.clone();
        let repair_mode = mode.clone();
        let mut summary = instances::run_with_instance_restarted(&instance_id, |target| {
            let store = SessionStore::new(PathBuf::from(&target.codex_home));
            let summary = store.repair_visibility_with_options(
                repair_mode.as_deref(),
                provider,
                None,
                None,
                selected_session_ids.clone(),
            )?;
            if summary.reset_history_projection_count > 0 {
                store.hydrate_missing_history_projections(selected_session_ids.as_deref())?;
            }
            Ok(summary)
        })?;
        if let Some(item) = summary.items.first_mut() {
            item.instance_id = instance_id.clone();
            item.instance_name = instance_name;
            item.running = was_running;
        }
        mark_visibility_desktop_reloaded(&mut summary);
        if let Some(total) = combined.as_mut() {
            merge_visibility_repair_summary(total, summary);
        } else {
            combined = Some(summary);
        }
    }
    let mut summary = combined.ok_or_else(|| "没有匹配到需要修复的 Codex 实例".to_string())?;
    summary.message = format!(
        "已修复 {} 个 Codex 实例：扫描 {} 条会话，完成 {} 项修复，目标实例均已重启",
        summary.instance_count, summary.scanned, summary.repaired
    );
    Ok(summary)
}

#[tauri::command]
fn codex_list_session_visibility_repair_instances(
) -> Result<CodexSessionVisibilityRepairInstanceList, String> {
    let options = instances::list_codex_instances()?
        .into_iter()
        .map(|instance| {
            let current_provider =
                SessionStore::new(PathBuf::from(&instance.codex_home)).read_target_provider()?;
            Ok(CodexSessionVisibilityRepairInstanceOption {
                id: instance.id,
                name: instance.name,
                user_data_dir: instance.codex_home,
                current_provider,
                is_default: instance.is_default,
                running: instance.running,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(CodexSessionVisibilityRepairInstanceList {
        default_instance_id: instances::DEFAULT_INSTANCE_ID.to_string(),
        instances: options,
    })
}

fn merge_visibility_repair_summary(
    total: &mut CodexSessionVisibilityRepairSummary,
    mut next: CodexSessionVisibilityRepairSummary,
) {
    total.scanned += next.scanned;
    total.repaired += next.repaired;
    total.instance_count += next.instance_count;
    total.mutated_instance_count += next.mutated_instance_count;
    total.changed_rollout_file_count += next.changed_rollout_file_count;
    total.updated_sqlite_row_count += next.updated_sqlite_row_count;
    total.updated_sqlite_timestamp_row_count += next.updated_sqlite_timestamp_row_count;
    total.added_session_index_entry_count += next.added_session_index_entry_count;
    total.updated_session_index_entry_count += next.updated_session_index_entry_count;
    total.updated_catalog_row_count += next.updated_catalog_row_count;
    total.verified_visible_session_count += next.verified_visible_session_count;
    total.skipped_non_sidebar_session_count += next.skipped_non_sidebar_session_count;
    total.remaining_invisible_session_count += next.remaining_invisible_session_count;
    total.created_local_project_count += next.created_local_project_count;
    total.assigned_local_project_session_count += next.assigned_local_project_session_count;
    total.verified_local_project_count += next.verified_local_project_count;
    total.skipped_local_project_session_count += next.skipped_local_project_session_count;
    total.recreated_generated_image_count += next.recreated_generated_image_count;
    total.verified_generated_image_count += next.verified_generated_image_count;
    total.invalid_generated_image_count += next.invalid_generated_image_count;
    total.reset_history_projection_count += next.reset_history_projection_count;
    total.recovered_context_count += next.recovered_context_count;
    total.desktop_reload_required |= next.desktop_reload_required;
    total.desktop_reload_performed |= next.desktop_reload_performed;
    total.backup_dirs.append(&mut next.backup_dirs);
    total.items.append(&mut next.items);
    total.warnings.append(&mut next.warnings);
}

#[tauri::command]
fn codex_list_session_visibility_repair_providers(
) -> Result<CodexSessionVisibilityRepairProviderList, String> {
    SessionStore::default().list_visibility_repair_providers()
}

fn switcher_data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = std::env::var_os("CODEX_SWITCHER_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
    {
        return path;
    }
    default_switcher_data_dir()
}

#[cfg(test)]
fn default_switcher_data_dir() -> PathBuf {
    test_switcher_data_dir()
}

#[cfg(not(test))]
fn default_switcher_data_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .join(".codex_switcher")
}

#[cfg(test)]
fn test_switcher_data_dir() -> PathBuf {
    let thread_id = format!("{:?}", std::thread::current().id())
        .chars()
        .filter(|value| value.is_ascii_alphanumeric())
        .collect::<String>();
    std::env::temp_dir()
        .join("codex-switcher-tests")
        .join(format!("{}-{}", std::process::id(), thread_id))
}

pub(crate) fn switcher_account_dir() -> PathBuf {
    switcher_data_dir().join("account")
}

fn switcher_session_dir() -> PathBuf {
    switcher_data_dir().join("session")
}

fn switcher_session_trash_dir() -> PathBuf {
    switcher_data_dir().join("session-trash")
}

fn codex_session_trash_dir(codex_home: &Path) -> PathBuf {
    switcher_session_trash_dir().join(short_hash(&codex_home.to_string_lossy()))
}

fn switcher_statistics_dir() -> PathBuf {
    switcher_data_dir().join("statistics")
}

fn switcher_config_data_dir() -> PathBuf {
    switcher_data_dir().join("data")
}

fn switcher_config_backup_dir() -> PathBuf {
    switcher_data_dir().join("config-backups")
}

fn codex_config_backup_path(codex_home: &Path, kind: CodexConfigFileKind) -> PathBuf {
    switcher_config_backup_dir()
        .join(short_hash(&codex_home.to_string_lossy()))
        .join(format!("{}.codex-switcher.bak", kind.file_name()))
}

fn switcher_backup_dir() -> PathBuf {
    switcher_data_dir().join("backup")
}

fn short_hash(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest
        .iter()
        .map(|byte| format!("{:02x}", byte))
        .take(12)
        .collect()
}

fn ensure_switcher_data_dirs() -> Result<(), String> {
    for dir in [
        switcher_data_dir(),
        switcher_account_dir(),
        switcher_session_dir(),
        switcher_statistics_dir(),
        switcher_config_data_dir(),
        switcher_backup_dir(),
    ] {
        std::fs::create_dir_all(&dir).map_err(|error| {
            format!(
                "创建 Codex Switcher 数据目录失败 ({}): {}",
                dir.display(),
                error
            )
        })?;
    }
    Ok(())
}

fn write_switcher_backup_zip<F>(
    backup_path: &Path,
    backup_json: &str,
    progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(u8, &str),
{
    progress(20, "正在创建 ZIP 文件...");
    let file = std::fs::File::create(backup_path)
        .map_err(|error| format!("创建 ZIP 备份失败: {}", error))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::FileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    zip.start_file("backup.json", options)
        .map_err(|error| format!("写入备份 JSON 失败: {}", error))?;
    zip.write_all(backup_json.as_bytes())
        .map_err(|error| format!("写入备份 JSON 失败: {}", error))?;
    progress(30, "正在写入 Codex Switcher 数据...");
    let root = switcher_data_dir();
    let excluded_dirs = default_backup_excluded_paths(&root);
    add_directory_to_backup_zip(&mut zip, &root, &root, "data", &excluded_dirs, options)?;
    progress(50, "正在写入 Codex 会话记录...");
    add_default_codex_sessions_to_backup_zip(&mut zip, options, progress)?;
    progress(92, "正在压缩并完成 ZIP...");
    zip.finish()
        .map_err(|error| format!("完成 ZIP 备份失败: {}", error))?;
    Ok(())
}

fn default_backup_excluded_paths(root: &Path) -> Vec<PathBuf> {
    vec![
        root.join("backup"),
        root.join("session"),
        root.join("instances"),
        root.join(acp::DATA_DIR),
        root.join("data").join("codex-instances.json"),
        root.join("config-backups"),
        root.join("visibility-backups"),
        root.join("session-edit-backups"),
    ]
}

fn write_session_backup_zip<F>(
    backup_path: &Path,
    backup_json: &str,
    codex_home: &Path,
    progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(u8, &str),
{
    progress(20, "正在创建会话 ZIP 文件...");
    let file = std::fs::File::create(backup_path)
        .map_err(|error| format!("创建会话 ZIP 备份失败: {}", error))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::FileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    zip.start_file("backup.json", options)
        .map_err(|error| format!("写入会话备份 JSON 失败: {}", error))?;
    zip.write_all(backup_json.as_bytes())
        .map_err(|error| format!("写入会话备份 JSON 失败: {}", error))?;
    progress(35, "正在写入 Codex 会话数据...");
    add_codex_sessions_to_backup_zip_from(&mut zip, options, progress, codex_home)?;
    progress(92, "正在压缩并完成会话 ZIP...");
    zip.finish()
        .map_err(|error| format!("完成会话 ZIP 备份失败: {}", error))?;
    Ok(())
}

fn add_directory_to_backup_zip(
    zip: &mut zip::ZipWriter<std::fs::File>,
    root: &Path,
    current: &Path,
    archive_prefix: &str,
    excluded_dirs: &[PathBuf],
    options: zip::write::FileOptions,
) -> Result<(), String> {
    if !current.exists() || excluded_dirs.iter().any(|dir| current.starts_with(dir)) {
        return Ok(());
    }
    for entry in std::fs::read_dir(current)
        .map_err(|error| format!("读取备份数据目录失败 ({}): {}", current.display(), error))?
    {
        let path = entry
            .map_err(|error| format!("读取备份数据文件失败: {}", error))?
            .path();
        if excluded_dirs.iter().any(|dir| path.starts_with(dir)) {
            continue;
        }
        if path.is_dir() {
            add_directory_to_backup_zip(zip, root, &path, archive_prefix, excluded_dirs, options)?;
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|error| format!("计算备份相对路径失败: {}", error))?;
        let name = format!(
            "{}/{}",
            archive_prefix.trim_matches('/'),
            relative.to_string_lossy().replace('\\', "/")
        );
        add_file_to_backup_zip(zip, &path, &name, options)?;
    }
    Ok(())
}

fn add_directory_to_backup_zip_skipping_shadow(
    zip: &mut zip::ZipWriter<std::fs::File>,
    root: &Path,
    current: &Path,
    shadow_root: &Path,
    archive_prefix: &str,
    options: zip::write::FileOptions,
) -> Result<(), String> {
    if !current.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(current)
        .map_err(|error| format!("读取备份数据目录失败 ({}): {}", current.display(), error))?
    {
        let path = entry
            .map_err(|error| format!("读取备份数据文件失败: {}", error))?
            .path();
        let relative = path
            .strip_prefix(root)
            .map_err(|error| format!("计算备份相对路径失败: {}", error))?;
        if path.is_dir() {
            add_directory_to_backup_zip_skipping_shadow(
                zip,
                root,
                &path,
                shadow_root,
                archive_prefix,
                options,
            )?;
            continue;
        }
        if shadow_root.join(relative).exists() {
            continue;
        }
        let name = format!(
            "{}/{}",
            archive_prefix.trim_matches('/'),
            relative.to_string_lossy().replace('\\', "/")
        );
        add_file_to_backup_zip(zip, &path, &name, options)?;
    }
    Ok(())
}

fn add_file_to_backup_zip(
    zip: &mut zip::ZipWriter<std::fs::File>,
    path: &Path,
    archive_name: &str,
    options: zip::write::FileOptions,
) -> Result<(), String> {
    if !path.is_file() {
        return Ok(());
    }
    zip.start_file(archive_name, options)
        .map_err(|error| format!("写入备份文件失败: {}", error))?;
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("读取备份文件失败: {}", error))?;
    std::io::copy(&mut file, zip).map_err(|error| format!("写入备份文件失败: {}", error))?;
    Ok(())
}

fn add_default_codex_sessions_to_backup_zip(
    zip: &mut zip::ZipWriter<std::fs::File>,
    options: zip::write::FileOptions,
    progress: &mut impl FnMut(u8, &str),
) -> Result<(), String> {
    // Default/full backups intentionally include only the official instance.
    // Managed multi-open instances must be backed up through the explicit
    // per-instance manual session backup command.
    let codex_home = default_codex_home();
    add_codex_sessions_to_backup_zip_from(zip, options, progress, &codex_home)
}

fn add_codex_sessions_to_backup_zip_from(
    zip: &mut zip::ZipWriter<std::fs::File>,
    options: zip::write::FileOptions,
    progress: &mut impl FnMut(u8, &str),
    codex_home: &Path,
) -> Result<(), String> {
    migrate_legacy_session_trash(codex_home);
    progress(55, "正在备份会话文件...");
    add_directory_to_backup_zip(
        zip,
        &codex_home.join("sessions"),
        &codex_home.join("sessions"),
        "codex/sessions",
        &[],
        options,
    )?;
    progress(75, "正在备份会话生成图片...");
    add_directory_to_backup_zip(
        zip,
        &codex_home.join("generated_images"),
        &codex_home.join("generated_images"),
        "codex/generated_images",
        &[],
        options,
    )?;
    progress(84, "正在备份会话回收站...");
    let session_trash_dir = codex_session_trash_dir(codex_home);
    add_directory_to_backup_zip(
        zip,
        &session_trash_dir,
        &session_trash_dir,
        "codex/session-trash",
        &[],
        options,
    )?;
    add_directory_to_backup_zip_skipping_shadow(
        zip,
        &legacy_session_trash_dir(codex_home),
        &legacy_session_trash_dir(codex_home),
        &session_trash_dir,
        "codex/session-trash",
        options,
    )?;
    progress(89, "正在备份会话索引...");
    for filename in ["session_index.jsonl", "session_index.jsonl.bak"] {
        add_file_to_backup_zip(
            zip,
            &codex_home.join(filename),
            &format!("codex/{}", filename),
            options,
        )?;
    }
    Ok(())
}

fn codex_session_backup_summary(codex_home: &Path) -> Value {
    migrate_legacy_session_trash(codex_home);
    serde_json::json!({
        "sessionsDir": codex_home.join("sessions").to_string_lossy().to_string(),
        "sessionFiles": count_files_under(&codex_home.join("sessions")),
        "generatedImageFiles": count_files_under(&codex_home.join("generated_images")),
        "trashedSessionFiles": count_session_trash_backup_files(codex_home),
        "includesSessionIndex": codex_home.join("session_index.jsonl").is_file(),
    })
}

fn legacy_session_trash_dir(codex_home: &Path) -> PathBuf {
    codex_home.join(".codex-switcher").join("session-trash")
}

fn migrate_legacy_session_trash(codex_home: &Path) {
    migrate_directory_files(
        &legacy_session_trash_dir(codex_home),
        &codex_session_trash_dir(codex_home),
    );
}

fn migrate_directory_files(from: &Path, to: &Path) {
    if !from.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(from) else {
        return;
    };
    if std::fs::create_dir_all(to).is_err() {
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
        if std::fs::rename(&source, &target).is_err() && std::fs::copy(&source, &target).is_ok() {
            let _ = std::fs::remove_file(&source);
        }
    }
}

fn count_session_trash_backup_files(codex_home: &Path) -> usize {
    let primary = codex_session_trash_dir(codex_home);
    let legacy = legacy_session_trash_dir(codex_home);
    count_files_under(&primary) + count_files_under_skipping_shadow(&legacy, &legacy, &primary)
}

fn switcher_statistics_backup_summary() -> Value {
    let statistics_dir = switcher_statistics_dir();
    let includes_usage_json_cache = statistics_dir.join("usage_logs.json").is_file();
    let includes_usage_database = statistics_dir.join("usage.sqlite").is_file();
    serde_json::json!({
        "statisticsDir": statistics_dir.to_string_lossy().to_string(),
        "files": count_files_under(&statistics_dir),
        "includesUsageCache": includes_usage_json_cache || includes_usage_database,
        "includesUsageJsonCache": includes_usage_json_cache,
        "includesUsageDatabase": includes_usage_database,
        "includesPricing": statistics_dir.join("pricing.json").is_file(),
        "includesPricingConfig": statistics_dir.join("pricing_config.json").is_file(),
    })
}

fn count_files_under(path: &Path) -> usize {
    if !path.exists() {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                count_files_under(&path)
            } else if path.is_file() {
                1
            } else {
                0
            }
        })
        .sum()
}

fn count_files_under_skipping_shadow(root: &Path, current: &Path, shadow_root: &Path) -> usize {
    if !current.exists() {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(current) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                return count_files_under_skipping_shadow(root, &path, shadow_root);
            }
            if !path.is_file() {
                return 0;
            }
            let Ok(relative) = path.strip_prefix(root) else {
                return 0;
            };
            if shadow_root.join(relative).exists() {
                0
            } else {
                1
            }
        })
        .sum()
}

struct PreparedBackupEntry {
    target: PathBuf,
    staged_path: PathBuf,
}

struct PreparedBackupArchive {
    _staging_dir: TempDir,
    entries: Vec<PreparedBackupEntry>,
}

fn prepare_backup_archive_files_with<F>(
    archive: &mut zip::ZipArchive<std::fs::File>,
    restore_target: F,
) -> Result<PreparedBackupArchive, String>
where
    F: Fn(&str) -> Option<PathBuf>,
{
    let staging_dir =
        tempfile::tempdir().map_err(|error| format!("创建恢复临时目录失败: {}", error))?;
    let mut entries = Vec::new();
    let mut targets = HashSet::new();
    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .map_err(|error| format!("读取 ZIP 文件条目失败: {}", error))?;
        if file.is_dir() {
            continue;
        }
        let Some(target) = restore_target(file.name()) else {
            continue;
        };
        if !targets.insert(target.clone()) {
            return Err(format!("备份中存在重复恢复目标: {}", target.display()));
        }
        let staged_path = staging_dir.path().join(format!("{index:08x}.restore"));
        let mut output = std::fs::File::create(&staged_path)
            .map_err(|error| format!("创建恢复临时文件失败: {}", error))?;
        std::io::copy(&mut file, &mut output)
            .and_then(|_| output.sync_all())
            .map_err(|error| format!("校验备份文件失败 ({}): {}", target.display(), error))?;
        entries.push(PreparedBackupEntry {
            target,
            staged_path,
        });
    }
    Ok(PreparedBackupArchive {
        _staging_dir: staging_dir,
        entries,
    })
}

fn validate_prepared_switcher_backup(prepared: &mut PreparedBackupArchive) -> Result<(), String> {
    let account_database = switcher_account_dir().join("accounts.json");
    let app_settings = switcher_config_data_dir().join("settings.json");
    let push_settings = push::settings_path();
    for entry in &prepared.entries {
        if entry.target == account_database {
            account::validate_account_database_backup(&entry.staged_path)?;
        } else if entry.target == app_settings {
            let file = std::fs::File::open(&entry.staged_path)
                .map_err(|error| format!("打开备份应用设置失败: {}", error))?;
            serde_json::from_reader::<_, CodexSwitcherSettings>(file)
                .map_err(|error| format!("备份应用设置无效: {}", error))?;
        } else if entry.target == push_settings {
            push::validate_settings_backup(&entry.staged_path)?;
        }
    }
    normalize_prepared_sqlite_databases(prepared)
}

fn normalize_prepared_sqlite_databases(prepared: &mut PreparedBackupArchive) -> Result<(), String> {
    let database_targets = prepared
        .entries
        .iter()
        .filter(|entry| entry.target.extension().and_then(|value| value.to_str()) == Some("sqlite"))
        .map(|entry| entry.target.clone())
        .collect::<Vec<_>>();
    for target in database_targets {
        let staged_database = prepared
            .entries
            .iter()
            .find(|entry| entry.target == target)
            .map(|entry| entry.staged_path.clone())
            .ok_or_else(|| format!("备份数据库条目不存在: {}", target.display()))?;
        let wal_target = path_with_suffix(&target, "-wal");
        if let Some(wal_path) = prepared
            .entries
            .iter()
            .find(|entry| entry.target == wal_target)
            .map(|entry| entry.staged_path.clone())
        {
            std::fs::rename(&wal_path, path_with_suffix(&staged_database, "-wal"))
                .map_err(|error| format!("准备备份数据库 WAL 失败: {}", error))?;
        }
        let connection = rusqlite::Connection::open(&staged_database)
            .map_err(|error| format!("打开备份数据库失败 ({}): {}", target.display(), error))?;
        let quick_check = connection
            .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
            .map_err(|error| format!("校验备份数据库失败 ({}): {}", target.display(), error))?;
        if quick_check != "ok" {
            return Err(format!(
                "备份数据库校验失败 ({}): {}",
                target.display(),
                quick_check
            ));
        }
        connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|error| format!("整理备份数据库失败 ({}): {}", target.display(), error))?;
    }
    prepared
        .entries
        .retain(|entry| !is_sqlite_sidecar(&entry.target));
    Ok(())
}

fn apply_prepared_backup_archive(prepared: &PreparedBackupArchive) -> Result<(), String> {
    for entry in &prepared.entries {
        let input = std::fs::File::open(&entry.staged_path)
            .map_err(|error| format!("打开恢复临时文件失败: {}", error))?;
        write_reader_atomic(&entry.target, input).map_err(|error| {
            format!(
                "原子恢复备份文件失败 ({}): {}",
                entry.target.display(),
                error
            )
        })?;
    }
    Ok(())
}

fn remove_restored_database_sidecars(prepared: &PreparedBackupArchive) -> Result<(), String> {
    for entry in prepared
        .entries
        .iter()
        .filter(|entry| entry.target.extension().and_then(|value| value.to_str()) == Some("sqlite"))
    {
        for suffix in ["-wal", "-shm"] {
            let sidecar = path_with_suffix(&entry.target, suffix);
            match std::fs::remove_file(&sidecar) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "清理数据库临时文件失败 ({}): {}",
                        sidecar.display(),
                        error
                    ));
                }
            }
        }
    }
    Ok(())
}

fn path_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn is_sqlite_sidecar(path: &Path) -> bool {
    path.file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|name| name.ends_with(".sqlite-wal") || name.ends_with(".sqlite-shm"))
}

fn backup_entry_restore_target(name: &str) -> Option<PathBuf> {
    backup_session_entry_restore_target(name).or_else(|| backup_data_entry_restore_target(name))
}

fn backup_session_entry_restore_target(name: &str) -> Option<PathBuf> {
    backup_session_entry_restore_target_for(&default_codex_home(), name)
}

fn backup_session_entry_restore_target_for(codex_home: &Path, name: &str) -> Option<PathBuf> {
    let normalized = name.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute()
        || normalized
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    normalized
        .strip_prefix("codex/sessions/")
        .map(|relative| codex_home.join("sessions").join(relative))
        .or_else(|| {
            normalized
                .strip_prefix("codex/generated_images/")
                .map(|relative| codex_home.join("generated_images").join(relative))
        })
        .or_else(|| {
            normalized
                .strip_prefix("codex/session-trash/")
                .map(|relative| codex_session_trash_dir(codex_home).join(relative))
        })
        .or_else(|| {
            ["session_index.jsonl", "session_index.jsonl.bak"]
                .into_iter()
                .find_map(|filename| {
                    (normalized == format!("codex/{}", filename)).then(|| codex_home.join(filename))
                })
        })
}

fn backup_data_entry_restore_target(name: &str) -> Option<PathBuf> {
    let normalized = name.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute()
        || normalized
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    normalized
        .strip_prefix("data/")
        .filter(|relative| {
            !relative
                .split('/')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(acp::DATA_DIR))
        })
        .map(|relative| switcher_data_dir().join(relative))
}

fn backup_file_info(path: &Path) -> Result<CodexSwitcherBackupFile, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("读取备份文件信息失败 ({}): {}", path.display(), error))?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| {
            chrono::DateTime::<chrono::Utc>::from(std::time::UNIX_EPOCH + duration).to_rfc3339()
        })
        .unwrap_or_else(|| "未知时间".to_string());
    Ok(CodexSwitcherBackupFile {
        name: path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("backup.zip")
            .to_string(),
        path: path.to_string_lossy().to_string(),
        created_at: modified,
        size_bytes: metadata.len(),
        source_instance_id: None,
        source_instance_name: None,
        manual: false,
    })
}

fn enrich_session_backup_file_info(mut info: CodexSwitcherBackupFile) -> CodexSwitcherBackupFile {
    info.manual = true;
    let manifest = (|| {
        let file = std::fs::File::open(&info.path).ok()?;
        let mut archive = zip::ZipArchive::new(file).ok()?;
        let mut content = String::new();
        archive
            .by_name("backup.json")
            .ok()?
            .read_to_string(&mut content)
            .ok()?;
        serde_json::from_str::<Value>(&content).ok()
    })();
    if let Some(manifest) = manifest {
        info.source_instance_id = manifest
            .pointer("/sourceInstance/id")
            .and_then(Value::as_str)
            .map(str::to_string);
        info.source_instance_name = manifest
            .pointer("/sourceInstance/name")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    info
}

fn validate_backup_zip_path(path: &str) -> Result<PathBuf, String> {
    validate_backup_zip_path_in_dir(path, &switcher_backup_dir(), "备份")
}

fn validate_session_backup_zip_path(path: &str) -> Result<PathBuf, String> {
    validate_backup_zip_path_in_dir(path, &switcher_session_dir(), "会话备份")
}

fn validate_backup_zip_path_in_dir(
    path: &str,
    base_dir: &Path,
    label: &str,
) -> Result<PathBuf, String> {
    let backup_dir = base_dir
        .canonicalize()
        .map_err(|error| format!("读取{}目录失败: {}", label, error))?;
    let backup_path = PathBuf::from(path)
        .canonicalize()
        .map_err(|error| format!("读取备份文件失败: {}", error))?;
    if !backup_path.starts_with(&backup_dir)
        || backup_path.extension().and_then(|value| value.to_str()) != Some("zip")
    {
        return Err(format!("只能操作{}目录内的 ZIP 文件", label));
    }
    Ok(backup_path)
}

fn switcher_settings_path() -> PathBuf {
    migrate_legacy_settings_path();
    switcher_config_data_dir().join("settings.json")
}

fn migrate_legacy_settings_path() {
    let next = switcher_config_data_dir().join("settings.json");
    if next.exists() {
        return;
    }
    let legacy_roots = [
        dirs::data_dir()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
            .join("codex-switcher"),
        switcher_data_dir(),
    ];
    if let Some(source) = legacy_roots
        .iter()
        .map(|root| root.join("settings.json"))
        .find(|path| path.exists())
    {
        let _ = std::fs::create_dir_all(switcher_config_data_dir());
        let _ = std::fs::copy(source, next);
    }
}

fn default_codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
        .unwrap_or_else(|| PathBuf::from(".codex"))
}

fn read_switcher_settings() -> Result<CodexSwitcherSettings, String> {
    let path = switcher_settings_path();
    if !path.exists() {
        return Ok(CodexSwitcherSettings::default());
    }
    let content =
        std::fs::read_to_string(&path).map_err(|error| format!("读取设置失败: {}", error))?;
    serde_json::from_str::<CodexSwitcherSettings>(&content)
        .map(CodexSwitcherSettings::normalized)
        .map_err(|error| format!("解析设置失败: {}", error))
}

fn lock_switcher_settings() -> Result<MutexGuard<'static, ()>, String> {
    SWITCHER_SETTINGS_LOCK
        .lock()
        .map_err(|_| "应用设置锁已损坏".to_string())
}

fn write_switcher_settings(settings: &CodexSwitcherSettings) -> Result<(), String> {
    let settings = settings.clone().normalized();
    std::fs::create_dir_all(switcher_config_data_dir())
        .map_err(|error| format!("创建设置目录失败: {}", error))?;
    let content = serde_json::to_vec_pretty(&settings)
        .map_err(|error| format!("序列化设置失败: {}", error))?;
    write_bytes_atomic(&switcher_settings_path(), &content)
        .map_err(|error| format!("写入设置失败: {}", error))
}

pub(crate) async fn fetch_codex_quota_for_account(account_id: &str) -> Result<CodexQuota, String> {
    fetch_codex_quota(account_id, false).await
}

async fn fetch_codex_quota(
    account_id: &str,
    force_subscription_refresh: bool,
) -> Result<CodexQuota, String> {
    let resolved_id = AccountStore::default().resolve_account_id(account_id)?;
    let account_id = resolved_id.as_str();
    let source = refreshed_quota_source_account(account_id).await?;
    let accounts = AccountStore::default().list_accounts()?;
    let target = accounts
        .iter()
        .find(|item| item.id == account_id)
        .cloned()
        .ok_or_else(|| "账号不存在".to_string())?;
    let access_token = source.tokens.access_token.trim();
    if access_token.is_empty() {
        return Err("OAuth access_token 为空，无法查询额度".to_string());
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| format!("初始化额度请求失败: {}", error))?;
    let mut request = client
        .get("https://chatgpt.com/backend-api/wham/usage")
        .bearer_auth(access_token)
        .header("OpenAI-Beta", "codex-1");
    if let Some(remote_account_id) = account::chatgpt_account_id(&source) {
        request = request.header("ChatGPT-Account-Id", remote_account_id);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("请求额度失败: {}", error))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("读取额度响应失败: {}", error))?;
    if !status.is_success() {
        return Err(format!(
            "额度接口返回 {}: {}",
            status,
            compact_http_body(&body)
        ));
    }
    let raw: Value =
        serde_json::from_str(&body).map_err(|error| format!("解析额度 JSON 失败: {}", error))?;
    let mut quota = parse_codex_quota(raw);
    hydrate_reset_credits_once(
        &client,
        &source,
        target.quota.as_ref(),
        source.quota.as_ref(),
        &mut quota,
    )
    .await;
    if let Err(error) = subscription::refresh_account_subscription(
        &source.id,
        force_subscription_refresh,
        Some(&quota),
    )
    .await
    {
        eprintln!(
            "刷新 Codex 额度后同步订阅状态失败: account_id={}, error={error}",
            source.id
        );
    }
    Ok(quota)
}

fn quota_source_account(account_id: &str) -> Result<CodexAccount, String> {
    let resolved_id = AccountStore::default().resolve_account_id(account_id)?;
    let account_id = resolved_id.as_str();
    let accounts = AccountStore::default().list_accounts()?;
    let account = accounts
        .iter()
        .find(|item| item.id == account_id)
        .cloned()
        .ok_or_else(|| "账号不存在".to_string())?;
    quota_source_account_from_accounts(&accounts, &account)
}

async fn refreshed_quota_source_account(account_id: &str) -> Result<CodexAccount, String> {
    let source = quota_source_account(account_id)?;
    token_keeper::ensure_fresh_access_token(&source.id, "额度刷新前 Token 需要续期").await
}

fn quota_source_account_from_accounts(
    accounts: &[CodexAccount],
    account: &CodexAccount,
) -> Result<CodexAccount, String> {
    let source = if account.auth_mode.as_deref() == Some("apikey") {
        let bound_id = account
            .bound_oauth_account_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "API Key 账号未绑定 OAuth，无法查询 Codex 额度".to_string())?;
        accounts
            .iter()
            .find(|item| item.id == bound_id)
            .cloned()
            .ok_or_else(|| "绑定的 OAuth 账号不存在".to_string())?
    } else {
        account.clone()
    };
    Ok(source)
}

async fn hydrate_reset_credits_once(
    client: &reqwest::Client,
    source: &CodexAccount,
    target_cached_quota: Option<&CodexQuota>,
    source_cached_quota: Option<&CodexQuota>,
    quota: &mut CodexQuota,
) {
    if !quota.reset_credits.is_empty() {
        quota.reset_credits_next_expires_at = next_reset_credit_expires_at(&quota.reset_credits);
        return;
    }
    if quota.reset_credits_available == Some(0) {
        return;
    }

    let cached = reset_credits_from_cached_quota(target_cached_quota)
        .or_else(|| reset_credits_from_cached_quota(source_cached_quota));
    if let Some(credits) = cached {
        if !reset_credits_match_available_count(&credits, quota.reset_credits_available) {
            if let Ok((available_count, fetched_credits)) =
                fetch_codex_reset_credits(client, source).await
            {
                if !fetched_credits.is_empty() {
                    quota.reset_credits = fetched_credits;
                    quota.reset_credits_next_expires_at =
                        next_reset_credit_expires_at(&quota.reset_credits);
                    if quota.reset_credits_available.is_none() {
                        quota.reset_credits_available = available_count.or_else(|| {
                            Some(
                                quota
                                    .reset_credits
                                    .iter()
                                    .filter(|credit| is_available_reset_credit(credit))
                                    .count() as i64,
                            )
                        });
                    }
                }
            }
            return;
        }
        quota.reset_credits = credits;
        quota.reset_credits_next_expires_at = next_reset_credit_expires_at(&quota.reset_credits);
        if quota.reset_credits_available.is_none() {
            quota.reset_credits_available = Some(
                quota
                    .reset_credits
                    .iter()
                    .filter(|credit| is_available_reset_credit(credit))
                    .count() as i64,
            );
        }
        return;
    }
    if quota.reset_credits_available.is_none()
        && reset_credits_available_from_cached_quota(target_cached_quota)
            .or_else(|| reset_credits_available_from_cached_quota(source_cached_quota))
            == Some(0)
    {
        quota.reset_credits_available = Some(0);
        return;
    }

    if let Ok((available_count, credits)) = fetch_codex_reset_credits(client, source).await {
        if credits.is_empty() {
            if quota.reset_credits_available.is_none() {
                quota.reset_credits_available = available_count;
            }
            return;
        }
        quota.reset_credits = credits;
        quota.reset_credits_next_expires_at = next_reset_credit_expires_at(&quota.reset_credits);
        if quota.reset_credits_available.is_none() {
            quota.reset_credits_available = available_count.or_else(|| {
                Some(
                    quota
                        .reset_credits
                        .iter()
                        .filter(|credit| is_available_reset_credit(credit))
                        .count() as i64,
                )
            });
        }
    }
}

fn reset_credits_from_cached_quota(quota: Option<&CodexQuota>) -> Option<Vec<CodexResetCredit>> {
    let quota = quota?;
    if !quota.reset_credits.is_empty() {
        return Some(quota.reset_credits.clone());
    }
    let raw_data = quota.raw_data.as_ref()?;
    let container = raw_data.get("rate_limit_reset_credits").or_else(|| {
        raw_data
            .get("data")
            .and_then(|data| data.get("rate_limit_reset_credits"))
    });
    let credits = parse_reset_credit_records(container);
    (!credits.is_empty()).then_some(credits)
}

fn reset_credits_match_available_count(
    credits: &[CodexResetCredit],
    available_count: Option<i64>,
) -> bool {
    let Some(available_count) = available_count else {
        return true;
    };
    let cached_available = credits
        .iter()
        .filter(|credit| is_available_reset_credit(credit))
        .count() as i64;
    cached_available == available_count
}

fn reset_credits_available_from_cached_quota(quota: Option<&CodexQuota>) -> Option<i64> {
    quota.and_then(|value| value.reset_credits_available)
}

async fn fetch_codex_reset_credits(
    client: &reqwest::Client,
    source: &CodexAccount,
) -> Result<(Option<i64>, Vec<CodexResetCredit>), String> {
    let access_token = source.tokens.access_token.trim();
    if access_token.is_empty() {
        return Err("OAuth access_token 为空，无法查询重置次数".to_string());
    }
    let response = client
        .get("https://chatgpt.com/backend-api/wham/rate-limit-reset-credits")
        .bearer_auth(access_token)
        .header("OpenAI-Beta", "codex-1")
        .header("Referer", "https://chatgpt.com/")
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        .map_err(|error| format!("请求重置次数明细失败: {}", error))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("读取重置次数明细响应失败: {}", error))?;
    if !status.is_success() {
        return Err(format!(
            "重置次数明细接口返回 {}: {}",
            status,
            compact_http_body(&body)
        ));
    }
    let raw: Value = serde_json::from_str(&body)
        .map_err(|error| format!("解析重置次数明细 JSON 失败: {}", error))?;
    let credits = parse_reset_credit_records(Some(&raw));
    let available_count = parse_reset_credits_available_count(Some(&raw), &credits);
    Ok((available_count, credits))
}

fn parse_codex_quota(raw: Value) -> CodexQuota {
    let rate_limit = raw.get("rate_limit");
    let primary = rate_limit
        .and_then(|value| value.get("primary_window"))
        .filter(|value| value.is_object());
    let secondary = rate_limit
        .and_then(|value| value.get("secondary_window"))
        .filter(|value| value.is_object());
    let reset_credit_container = raw.get("rate_limit_reset_credits").or_else(|| {
        raw.get("data")
            .and_then(|data| data.get("rate_limit_reset_credits"))
    });
    let reset_credits = parse_reset_credit_records(reset_credit_container);
    let reset_credits_next_expires_at = next_reset_credit_expires_at(&reset_credits);
    let now = chrono::Utc::now().timestamp();
    CodexQuota {
        hourly_percentage: quota_remaining_percentage(primary),
        hourly_reset_time: quota_reset_time(primary, now),
        hourly_window_minutes: quota_window_minutes(primary),
        hourly_window_present: Some(primary.is_some()),
        weekly_percentage: quota_remaining_percentage(secondary),
        weekly_reset_time: quota_reset_time(secondary, now),
        weekly_window_minutes: quota_window_minutes(secondary),
        weekly_window_present: Some(secondary.is_some()),
        reset_credits_available: parse_reset_credits_available_count(
            reset_credit_container,
            &reset_credits,
        ),
        reset_credits,
        reset_credits_next_expires_at,
        raw_data: Some(raw),
    }
}

fn parse_reset_credits_available_count(
    container: Option<&Value>,
    credits: &[CodexResetCredit],
) -> Option<i64> {
    container
        .and_then(|value| {
            value
                .get("available_count")
                .or_else(|| value.get("availableCount"))
                .or_else(|| {
                    value.get("data").and_then(|data| {
                        data.get("available_count")
                            .or_else(|| data.get("availableCount"))
                    })
                })
        })
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_u64().and_then(|raw| i64::try_from(raw).ok()))
        })
        .or_else(|| {
            (!credits.is_empty()).then(|| {
                credits
                    .iter()
                    .filter(|credit| is_available_reset_credit(credit))
                    .count() as i64
            })
        })
}

fn next_reset_credit_expires_at(credits: &[CodexResetCredit]) -> Option<i64> {
    credits
        .iter()
        .filter(|credit| is_available_reset_credit(credit))
        .filter_map(|credit| credit.expires_at)
        .min()
}

fn parse_reset_credit_records(container: Option<&Value>) -> Vec<CodexResetCredit> {
    container
        .and_then(|value| {
            value
                .get("credits")
                .or_else(|| value.get("data").and_then(|data| data.get("credits")))
        })
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(parse_reset_credit_record)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

fn parse_reset_credit_record(value: &Value) -> Option<CodexResetCredit> {
    let record = value.as_object()?;
    let raw_status = extract_reset_credit_string(record, &["status", "state"]);
    let expires_at =
        extract_reset_credit_timestamp(record, &["expires_at", "expire_at", "expiresAt"]);
    let status = normalize_reset_credit_status(raw_status.as_deref(), expires_at);

    Some(CodexResetCredit {
        id: extract_reset_credit_string(record, &["id", "credit_id", "creditId"]),
        status,
        reset_type: extract_reset_credit_string(record, &["type", "reset_type", "resetType"]),
        granted_at: extract_reset_credit_timestamp(
            record,
            &["granted_at", "created_at", "grantedAt"],
        ),
        expires_at,
        redeemed_at: extract_reset_credit_timestamp(
            record,
            &["redeemed_at", "used_at", "consumed_at", "redeemedAt"],
        ),
        raw_status,
    })
}

fn extract_reset_credit_string(
    record: &serde_json::Map<String, Value>,
    keys: &[&str],
) -> Option<String> {
    keys.iter().find_map(|key| {
        let value = record.get(*key)?;
        match value {
            Value::String(text) => {
                let trimmed = text.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(flag) => Some(flag.to_string()),
            _ => None,
        }
    })
}

fn extract_reset_credit_timestamp(
    record: &serde_json::Map<String, Value>,
    keys: &[&str],
) -> Option<i64> {
    keys.iter()
        .find_map(|key| parse_reset_credit_timestamp(record.get(*key)))
}

fn parse_reset_credit_timestamp(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => {
            let mut timestamp = number
                .as_i64()
                .or_else(|| number.as_u64().and_then(|raw| i64::try_from(raw).ok()))?;
            if timestamp > 1_000_000_000_000 {
                timestamp /= 1000;
            }
            Some(timestamp)
        }
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(mut timestamp) = trimmed.parse::<i64>() {
                if timestamp > 1_000_000_000_000 {
                    timestamp /= 1000;
                }
                return Some(timestamp);
            }
            chrono::DateTime::parse_from_rfc3339(trimmed)
                .ok()
                .map(|date| date.timestamp())
        }
        _ => None,
    }
}

fn normalize_reset_credit_status(status: Option<&str>, expires_at: Option<i64>) -> Option<String> {
    let normalized = status
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_lowercase());
    if normalized.is_some() {
        return normalized;
    }

    expires_at
        .filter(|timestamp| *timestamp <= chrono::Utc::now().timestamp())
        .map(|_| "expired".to_string())
}

fn is_available_reset_credit(credit: &CodexResetCredit) -> bool {
    let status = credit
        .status
        .as_deref()
        .or(credit.raw_status.as_deref())
        .unwrap_or("available")
        .trim()
        .to_ascii_lowercase();
    if matches!(
        status.as_str(),
        "redeemed" | "used" | "consumed" | "expired"
    ) {
        return false;
    }

    credit
        .expires_at
        .map(|timestamp| timestamp > chrono::Utc::now().timestamp())
        .unwrap_or(true)
}

fn quota_remaining_percentage(window: Option<&Value>) -> i64 {
    let used = window
        .and_then(|value| value.get("used_percent"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    (100 - used).clamp(0, 100)
}

fn quota_reset_time(window: Option<&Value>, now: i64) -> Option<i64> {
    window
        .and_then(|value| value.get("reset_at"))
        .and_then(Value::as_i64)
        .or_else(|| {
            window
                .and_then(|value| value.get("reset_after_seconds"))
                .and_then(Value::as_i64)
                .map(|seconds| now + seconds)
        })
}

fn quota_window_minutes(window: Option<&Value>) -> Option<i64> {
    window
        .and_then(|value| value.get("limit_window_seconds"))
        .and_then(Value::as_i64)
        .map(|seconds| (seconds / 60).max(1))
}

pub(crate) fn compact_http_body(body: &str) -> String {
    let compact = body.split_whitespace().collect::<Vec<_>>().join(" ");
    compact.chars().take(300).collect()
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::{
        add_directory_to_backup_zip, backup_entry_restore_target, backup_file_info,
        codex_config_backup_path, codex_config_uses_custom_model_provider, codex_session_trash_dir,
        default_backup_excluded_paths, default_codex_home, delete_codex_config_toml_from,
        enrich_session_backup_file_info, format_codex_config_content, parse_codex_api_key_models,
        parse_codex_quota, prepare_backup_archive_files_with, read_codex_config_file_from,
        reset_codex_config_toml_in, rollback_file_on_error, run_with_codex_desktop_restart,
        switch_account_and_sync_session_provider, switcher_account_dir, switcher_data_dir,
        validate_prepared_switcher_backup, write_codex_config_file_to, AccountStore,
        CodexApiKeyModel, CodexConfigFileKind, SessionStore,
    };
    use serde_json::json;
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;
    use tempfile::tempdir;

    #[test]
    fn merged_account_settings_preserve_order_and_remove_duplicate_pins() {
        let mut settings = super::CodexSwitcherSettings::default();
        settings.custom_order = vec![
            "copy".to_string(),
            "other".to_string(),
            "original".to_string(),
        ];
        settings.pinned_account_ids = vec!["copy".to_string(), "original".to_string()];
        super::remap_settings_account_ids(
            &mut settings,
            &std::collections::BTreeMap::from([("copy".to_string(), "original".to_string())]),
        );
        assert_eq!(settings.custom_order, ["original", "other"]);
        assert_eq!(settings.pinned_account_ids, ["original"]);
    }

    #[test]
    fn custom_model_provider_requires_config_reset_before_switch() {
        let home = tempdir().expect("codex home");
        let config = home.path().join("config.toml");
        // 不存在 / 官方 Provider：不需要重置
        assert!(!codex_config_uses_custom_model_provider(&config));
        std::fs::write(&config, "model = \"gpt-5\"\n").unwrap();
        assert!(!codex_config_uses_custom_model_provider(&config));
        std::fs::write(&config, "model_provider = \"openai\"\n").unwrap();
        assert!(!codex_config_uses_custom_model_provider(&config));
        // API Key / 代理 Provider：需要先重置再导入账号
        std::fs::write(
            &config,
            "model_provider = \"cliproxyapi\"\n[model_providers.cliproxyapi]\nbase_url = \"http://127.0.0.1:17877/v1\"\n",
        )
        .unwrap();
        assert!(codex_config_uses_custom_model_provider(&config));
    }

    #[test]
    fn oauth_browser_handoff_requires_a_valid_callback_and_the_current_result_path() {
        use super::OAuthBrowserAction::*;

        let login = super::oauth::start_oauth_login().expect("start fixture login");
        let auth_url = url::Url::parse(&login.auth_url).unwrap();
        let state = auth_url
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1;
        let result_path = format!("/auth/result/{}", login.login_id);
        let start_path = format!("{}{}", super::OAUTH_BROWSER_START_PREFIX, login.login_id);
        let start_request = format!("GET {start_path} HTTP/1.1");
        let result_request = format!("GET {result_path} HTTP/1.1");
        let return_request = format!("POST {result_path} HTTP/1.1");
        let callback = format!("GET /auth/callback?code=fixture&state={state} HTTP/1.1");
        let mut accepted_callback = None;
        let mut respond = |line: &str| {
            super::oauth_browser_action(line, &login.login_id, &result_path, &mut accepted_callback)
        };

        assert_eq!(respond(&start_request), StartRedirect);
        assert_eq!(respond("GET /auth/start/old-login HTTP/1.1"), NotFound);
        assert_eq!(respond(&format!("POST {start_path} HTTP/1.1")), NotFound,);
        assert_eq!(respond(&result_request), NotFound);
        assert_eq!(respond(&return_request), NotFound);
        assert!(matches!(
            respond("GET /auth/callback?code=fixture&state=wrong HTTP/1.1"),
            InvalidCallback(_),
        ));
        assert_eq!(
            respond(&callback.replace("/auth/callback?", "/auth/callback-extra?")),
            NotFound,
        );
        assert_eq!(respond(&callback), Redirect { first: true });
        super::oauth::cancel_oauth_login(Some(&login.login_id)).unwrap();

        assert_eq!(respond(&start_request), NotFound);
        assert_eq!(respond(&callback), Redirect { first: false });
        assert_eq!(respond(&result_request), ResultPage);
        assert_eq!(respond(&return_request), ReturnToApp);
        assert_eq!(respond("POST /auth/result/old-login HTTP/1.1"), NotFound);
        assert_eq!(respond("POST /close-tab HTTP/1.1"), NotFound);
        assert_eq!(
            respond("GET /auth/callback?code=other&state=wrong HTTP/1.1"),
            NotFound,
        );
    }

    #[test]
    fn oauth_browser_callback_redirect_has_a_clean_uncached_result_url() {
        let mut response = Vec::new();
        super::write_oauth_response(
            &mut response,
            "303 See Other",
            Some("/auth/result/fixture"),
            "",
        )
        .unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 303 See Other\r\n"));
        assert!(response.contains("Location: /auth/result/fixture\r\n"));
        assert!(response.contains("Cache-Control: no-store\r\n"));
        assert!(response.contains("Referrer-Policy: no-referrer\r\n"));
        assert!(response.ends_with("Content-Length: 0\r\n\r\n"));
    }

    #[test]
    fn oauth_accept_treats_client_resets_and_aborts_as_transient() {
        for kind in [
            std::io::ErrorKind::WouldBlock,
            std::io::ErrorKind::Interrupted,
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::ConnectionAborted,
            std::io::ErrorKind::ConnectionRefused,
            std::io::ErrorKind::TimedOut,
            std::io::ErrorKind::BrokenPipe,
        ] {
            let error = std::io::Error::new(kind, "transient");
            assert!(super::is_transient_accept_error(&error), "{kind:?}");
        }
        assert!(super::is_transient_accept_error(
            &std::io::Error::from_raw_os_error(10054)
        ));
        assert!(super::is_transient_accept_error(
            &std::io::Error::from_raw_os_error(10053)
        ));
        assert!(!super::is_transient_accept_error(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "fatal"
        )));
    }

    #[test]
    fn oauth_request_reader_handles_speculative_eof_and_oversized_cookie_headers() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind test listener");
        let addr = listener.local_addr().unwrap();

        // 1. Speculative socket closed without sending bytes returns None.
        let speculative = thread::spawn(move || {
            let stream = std::net::TcpStream::connect(addr).unwrap();
            drop(stream);
        });
        let (mut server_stream, _) = listener.accept().unwrap();
        assert_eq!(super::read_oauth_request_line(&mut server_stream), None);
        speculative.join().unwrap();

        // 2. Oversized localhost cookie headers (> 64KB) still return the valid request line.
        let oversized = thread::spawn(move || {
            let mut stream = std::net::TcpStream::connect(addr).unwrap();
            let big_cookie = "x".repeat(70 * 1024);
            let request = format!(
                "GET /auth/callback?code=ok&state=st HTTP/1.1\r\nHost: localhost:1455\r\nCookie: huge={big_cookie}\r\n\r\n"
            );
            let _ = stream.write_all(request.as_bytes());
        });
        let (mut server_stream, _) = listener.accept().unwrap();
        assert_eq!(
            super::read_oauth_request_line(&mut server_stream).as_deref(),
            Some("GET /auth/callback?code=ok&state=st HTTP/1.1"),
        );
        oversized.join().unwrap();
    }

    #[test]
    fn tcp_listener_retry_succeeds_after_previous_listener_releases_port() {
        let previous = TcpListener::bind(("127.0.0.1", 0)).expect("bind previous listener");
        let port = previous
            .local_addr()
            .expect("previous listener address")
            .port();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            drop(previous);
        });

        let listener = super::bind_tcp_listener_with_retries(port, 10)
            .expect("bind succeeds after previous listener exits");
        assert_eq!(
            listener.local_addr().expect("listener address").port(),
            port
        );
        release.join().expect("release thread");
    }

    #[test]
    fn desktop_repair_restarts_codex_even_when_the_repair_fails() {
        let calls = std::cell::RefCell::new(Vec::new());

        let result = run_with_codex_desktop_restart(
            || {
                calls.borrow_mut().push("stop");
                Ok(())
            },
            || {
                calls.borrow_mut().push("repair");
                Err::<(), _>("repair failed".to_string())
            },
            || {
                calls.borrow_mut().push("start");
                Ok("started".to_string())
            },
        );

        assert_eq!(result, Err("repair failed".to_string()));
        assert_eq!(*calls.borrow(), vec!["stop", "repair", "start"]);
    }

    #[test]
    fn switching_without_repair_preserves_session_bytes_and_custom_config() {
        let storage = tempdir().unwrap();
        let codex = tempdir().unwrap();
        let directory = codex.path().join("sessions");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("unchanged.jsonl");
        let original = b"unparseable session data preserved exactly\n";
        std::fs::write(&path, original).unwrap();
        std::fs::write(
            codex.path().join("config.toml"),
            "model_provider = \"old-api\"\nmodel_reasoning_effort = \"high\"\n",
        )
        .unwrap();
        let accounts = AccountStore::new(storage.path().to_path_buf(), codex.path().to_path_buf());
        let oauth = accounts.import_from_json(&json!({
            "email":"fixture@example.com", "tokens":{"access_token":"fixture","id_token":"fixture","refresh_token":"fixture"}
        }).to_string()).unwrap().remove(0);
        let result = super::switch_account_with_session_options(
            &accounts,
            &SessionStore::new(codex.path().to_path_buf()),
            &oauth.id,
            false,
        )
        .unwrap();
        assert_eq!(result.synchronized_session_provider_count, 0);
        assert_eq!(std::fs::read(path).unwrap(), original);
        let config = std::fs::read_to_string(codex.path().join("config.toml")).unwrap();
        assert!(config.contains("model_reasoning_effort = \"high\""));
        assert!(config.contains("model_provider = \"openai\""));
        assert!(!codex.path().join("state_5.sqlite").exists());
    }

    #[test]
    fn acp_menu_is_opt_in_for_new_and_existing_settings() {
        let mut value = serde_json::to_value(super::CodexSwitcherSettings::default()).unwrap();
        assert_eq!(
            value.as_object_mut().unwrap().remove("acpMenuEnabled"),
            Some(json!(false))
        );
        let mut settings: super::CodexSwitcherSettings = serde_json::from_value(value).unwrap();
        assert!(!settings.acp_menu_enabled);
        settings.acp_menu_enabled = true;
        let saved = serde_json::to_value(settings.normalized()).unwrap();
        let loaded: super::CodexSwitcherSettings = serde_json::from_value(saved).unwrap();
        assert!(loaded.acp_menu_enabled);
    }

    #[test]
    fn switch_options_default_off_for_existing_settings_and_round_trip() {
        let mut value = serde_json::to_value(super::CodexSwitcherSettings::default()).unwrap();
        value.as_object_mut().unwrap().remove("apiModelSettings");
        value
            .as_object_mut()
            .unwrap()
            .remove("resetConfigOnAccountSwitch");
        value
            .as_object_mut()
            .unwrap()
            .remove("repairSessionsOnAccountSwitch");
        let mut settings: super::CodexSwitcherSettings = serde_json::from_value(value).unwrap();
        assert!(!settings.reset_config_on_account_switch);
        assert!(!settings.repair_sessions_on_account_switch);
        assert!(!settings.api_model_settings.reasoning_enabled);
        assert!(!settings.api_model_settings.disable_web_search);
        assert!(!settings.api_model_settings.fast_mode);
        settings.reset_config_on_account_switch = true;
        settings.repair_sessions_on_account_switch = true;
        settings.api_model_settings.disable_web_search = true;
        settings.api_model_settings.fast_mode = true;
        let loaded: super::CodexSwitcherSettings =
            serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        assert!(loaded.reset_config_on_account_switch);
        assert!(loaded.repair_sessions_on_account_switch);
        assert!(loaded.api_model_settings.disable_web_search);
        assert!(loaded.api_model_settings.fast_mode);
    }

    #[test]
    fn account_switch_recovers_images_and_resets_only_affected_projection() {
        let storage = tempdir().unwrap();
        let codex = tempdir().unwrap();
        let directory = codex.path().join("sessions");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("images.jsonl");
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let values = [
            json!({"type":"session_meta","ordinal":0,"payload":{"id":"images","history_mode":"paginated","model_provider":"openai"}}),
            json!({"type":"event_msg","ordinal":1,"payload":{"type":"task_started","turn_id":"turn"}}),
            json!({"type":"response_item","ordinal":2,"payload":{"type":"message","role":"user","id":"user-images","content":[
                {"type":"input_text","text":"Keep this message"},
                {"type":"input_image","image_url":format!("data:image/png;base64,{png}")},
                {"type":"input_image","image_url":format!("data:image/png;base64,{png}")},
                {"type":"input_image","image_url":format!("data:image/png;base64,{png}")},
                {"type":"input_image","image_url":format!("data:image/png;base64,{png}")}
            ]}}),
            json!({"type":"event_msg","ordinal":3,"payload":{"type":"item_completed","item":{"type":"UserMessage","id":"user-images","content":[
                {"type":"text","text":"Keep this message"},
                {"type":"local_image","path":"/missing/codex-clipboard-1.png"},
                {"type":"local_image","path":"/missing/codex-clipboard-2.png"},
                {"type":"local_image","path":"/missing/codex-clipboard-3.png"},
                {"type":"local_image","path":"/missing/codex-clipboard-4.png"}
            ]}}}),
            json!({"type":"turn_context","ordinal":4,"payload":{"model":"gpt-5.6-sol"}}),
            json!({"type":"event_msg","ordinal":5,"payload":{"type":"task_complete","turn_id":"turn"}}),
        ];
        let original = values.iter().map(|v| format!("{v}\n")).collect::<String>();
        std::fs::write(&path, &original).unwrap();
        let history =
            rusqlite::Connection::open(codex.path().join("thread_history_1.sqlite")).unwrap();
        history.execute_batch("
            CREATE TABLE thread_items (thread_id TEXT, item_id TEXT);
            CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT);
            CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER);
            INSERT INTO thread_items VALUES ('images','stale-image'), ('untouched','keep');
            INSERT INTO thread_turns VALUES ('images','turn'), ('untouched','keep');
            INSERT INTO thread_history_projection_state VALUES ('untouched',123,456);
        ").unwrap();
        history
            .execute(
                "INSERT INTO thread_history_projection_state VALUES ('images',?1,6)",
                [original.len() as i64],
            )
            .unwrap();
        drop(history);
        let accounts = AccountStore::new(storage.path().to_path_buf(), codex.path().to_path_buf());
        let sessions = SessionStore::new(codex.path().to_path_buf());
        let oauth = accounts.import_from_json(&json!({
            "email":"fixture@example.com", "tokens":{"access_token":"fixture","id_token":"fixture","refresh_token":"fixture"}
        }).to_string()).unwrap().remove(0);
        let result =
            switch_account_and_sync_session_provider(&accounts, &sessions, &oauth.id).unwrap();
        assert!(result.warning.is_none(), "{:?}", result.warning);
        let repaired = std::fs::read_to_string(&path).unwrap();
        let updated: Vec<serde_json::Value> = repaired
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(updated.len(), values.len());
        for (index, value) in updated.iter().enumerate() {
            assert_eq!(value["ordinal"], values[index]["ordinal"]);
            if index != 3 {
                assert_eq!(value, &values[index]);
            }
        }
        for item in updated[3]["payload"]["item"]["content"]
            .as_array()
            .unwrap()
            .iter()
            .skip(1)
        {
            let image = std::path::Path::new(item["path"].as_str().unwrap());
            assert!(image.starts_with(codex.path().join("generated_images/images")));
            assert_eq!(&std::fs::read(image).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
        }
        let history =
            rusqlite::Connection::open(codex.path().join("thread_history_1.sqlite")).unwrap();
        for table in [
            "thread_items",
            "thread_turns",
            "thread_history_projection_state",
        ] {
            let count: i64 = history
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE thread_id='images'"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 0);
            let count: i64 = history
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE thread_id='untouched'"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 1);
        }
        drop(history);
        let result =
            switch_account_and_sync_session_provider(&accounts, &sessions, &oauth.id).unwrap();
        assert!(result.warning.is_none());
        assert_eq!(std::fs::read_to_string(path).unwrap(), repaired);
    }

    #[test]
    fn configuration_change_keeps_provider_sync_when_a_rollout_is_invalid() {
        let codex = tempdir().unwrap();
        let sessions = codex.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let path = sessions.join("broken.jsonl");
        let content = concat!(
            "{\"type\":\"session_meta\",\"ordinal\":0,\"payload\":{\"id\":\"broken\",\"model_provider\":\"api\"}}\n",
            "invalid-json\n"
        );
        std::fs::write(&path, content).unwrap();
        let state = rusqlite::Connection::open(codex.path().join("state_5.sqlite")).unwrap();
        state.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, model_provider TEXT); INSERT INTO threads VALUES ('broken','api');").unwrap();
        let (count, warnings) = super::prepare_sessions_after_configuration_change(
            &SessionStore::new(codex.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(count, 1);
        assert!(warnings
            .iter()
            .any(|warning| warning.contains("模型修复未完成")));
        assert_eq!(std::fs::read_to_string(path).unwrap(), content);
        let provider: String = state
            .query_row(
                "SELECT model_provider FROM threads WHERE id='broken'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(provider, "openai");
    }

    #[test]
    fn full_repair_preparation_only_syncs_provider_and_preserves_rollouts() {
        let storage = tempdir().unwrap();
        let codex = tempdir().unwrap();
        let directory = codex.path().join("sessions");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("broken.jsonl");
        let original = "invalid session bytes must not be parsed twice\n";
        std::fs::write(&path, original).unwrap();
        let state = rusqlite::Connection::open(codex.path().join("state_5.sqlite")).unwrap();
        state.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, model_provider TEXT); INSERT INTO threads VALUES ('broken','api');").unwrap();
        let accounts = AccountStore::new(storage.path().to_path_buf(), codex.path().to_path_buf());
        let account = accounts.import_from_json(&json!({
            "email":"fixture@example.com", "tokens":{"access_token":"fixture","id_token":"fixture","refresh_token":"fixture"}
        }).to_string()).unwrap().remove(0);
        let sessions = SessionStore::new(codex.path().to_path_buf());
        for repair in [false, true] {
            let result =
                super::account_switch_result_before_full_repair(&sessions, account.clone(), repair)
                    .unwrap();
            assert_eq!(
                result.synchronized_session_provider_count,
                usize::from(repair)
            );
            assert!(result.warning.is_none(), "{:?}", result.warning);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
            let provider: String = state
                .query_row(
                    "SELECT model_provider FROM threads WHERE id='broken'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(provider, if repair { "openai" } else { "api" });
        }
    }

    #[test]
    fn bulk_repair_preserves_healthy_history_but_resets_stale_and_explicit_history() {
        let codex = tempdir().unwrap();
        let directory = codex.path().join("sessions");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("healthy.jsonl");
        let values = [
            json!({"type":"session_meta","ordinal":0,"payload":{"id":"healthy","model_provider":"openai","cwd":codex.path(),"source":"cli"}}),
            json!({"type":"event_msg","ordinal":1,"payload":{"type":"task_started","turn_id":"turn-1"}}),
            json!({"type":"event_msg","ordinal":2,"payload":{"type":"task_complete","turn_id":"turn-1"}}),
        ];
        std::fs::write(
            &path,
            values
                .iter()
                .map(|value| format!("{value}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let sessions = SessionStore::new(codex.path().to_path_buf());
        let initial = super::one_click_repair_session_store(&sessions, &mut |_| {}).unwrap();
        assert!(initial.warnings.is_empty(), "{:?}", initial.warnings);
        let content = std::fs::read_to_string(&path).unwrap();
        let next_ordinal = content
            .lines()
            .filter_map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["ordinal"].as_u64()
            })
            .max()
            .unwrap()
            + 1;
        let history =
            rusqlite::Connection::open(codex.path().join("thread_history_1.sqlite")).unwrap();
        history.execute_batch("CREATE TABLE thread_items (thread_id TEXT, item_id TEXT); CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT); CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER);").unwrap();
        let seed_projection = || {
            history.execute_batch("INSERT INTO thread_items VALUES ('healthy','item'); INSERT INTO thread_turns VALUES ('healthy','turn-1');").unwrap();
            history
                .execute(
                    "INSERT INTO thread_history_projection_state VALUES ('healthy',?1,?2)",
                    rusqlite::params![content.len() as i64, next_ordinal as i64],
                )
                .unwrap();
        };
        seed_projection();
        let healthy = super::one_click_repair_session_store(&sessions, &mut |_| {}).unwrap();
        assert_eq!(healthy.session_count, 1);
        assert_eq!(healthy.visibility.reset_history_projection_count, 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        let item_count: i64 = history
            .query_row("SELECT COUNT(*) FROM thread_items", [], |row| row.get(0))
            .unwrap();
        assert_eq!(item_count, 1);

        history
            .execute(
                "UPDATE thread_history_projection_state SET next_rollout_byte_offset=0",
                [],
            )
            .unwrap();
        let stale = super::one_click_repair_session_store(&sessions, &mut |_| {}).unwrap();
        assert_eq!(stale.visibility.reset_history_projection_count, 1);
        seed_projection();
        let explicit = sessions
            .repair_visibility_with_options(
                Some("deep"),
                Some("openai".into()),
                None,
                None,
                Some(vec!["healthy".into()]),
            )
            .unwrap();
        assert_eq!(explicit.reset_history_projection_count, 1);
    }

    #[test]
    fn bulk_repair_hydrates_legacy_projection_cleared_before_visibility() {
        let codex = tempdir().unwrap();
        let directory = codex.path().join("sessions");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("legacy.jsonl");
        let values = [
            json!({"type":"session_meta","ordinal":0,"payload":{"id":"legacy","model_provider":"api","cwd":codex.path(),"source":"cli"}}),
            json!({"type":"response_item","ordinal":1,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"legacy visible message"}]}}),
        ];
        let content = values
            .iter()
            .map(|value| format!("{value}\n"))
            .collect::<String>();
        std::fs::write(&path, &content).unwrap();
        let history =
            rusqlite::Connection::open(codex.path().join("thread_history_1.sqlite")).unwrap();
        history.execute_batch("CREATE TABLE thread_items (thread_id TEXT, item_id TEXT); CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT); CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER); INSERT INTO thread_items VALUES ('legacy','item'); INSERT INTO thread_turns VALUES ('legacy','turn');").unwrap();
        history
            .execute(
                "INSERT INTO thread_history_projection_state VALUES ('legacy',?1,2)",
                rusqlite::params![content.len() as i64],
            )
            .unwrap();
        let sessions = SessionStore::new(codex.path().to_path_buf());
        let outcome = super::one_click_repair_session_store(&sessions, &mut |_| {}).unwrap();
        assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
        assert!(outcome.model_compatibility.repaired_rollout_file_count > 0);
        assert_eq!(outcome.visibility.reset_history_projection_count, 0);
        let rows: i64 = history
            .query_row(
                "SELECT COUNT(*) FROM thread_history_projection_state",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
        let rebuilt = sessions
            .hydrate_missing_history_projections_with(None, |home, ids| {
                assert_eq!(home, codex.path());
                assert_eq!(ids, &["legacy".to_string()]);
                history
                    .execute(
                        "INSERT INTO thread_history_projection_state VALUES ('legacy',?1,2)",
                        rusqlite::params![std::fs::metadata(&path).unwrap().len() as i64],
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        assert_eq!(rebuilt, 1);
        assert_eq!(
            sessions
                .hydrate_missing_history_projections_with(None, |_, _| {
                    panic!("a healthy projection must not be rebuilt")
                })
                .unwrap(),
            0
        );
    }

    #[test]
    fn api_repair_reports_archived_image_failures_and_retains_switch_warnings() {
        let storage = tempdir().unwrap();
        let codex = tempdir().unwrap();
        let archived = codex.path().join("archived_sessions");
        std::fs::create_dir_all(&archived).unwrap();
        let values = [
            json!({"type":"session_meta","payload":{"id":"broken-image","model_provider":"openai"}}),
            json!({"type":"event_msg","payload":{"type":"image_generation_end","call_id":"broken","result":"not-base64"}}),
        ];
        std::fs::write(
            archived.join("broken.jsonl"),
            values.iter().map(|v| format!("{v}\n")).collect::<String>(),
        )
        .unwrap();
        let accounts = AccountStore::new(storage.path().to_path_buf(), codex.path().to_path_buf());
        let sessions = SessionStore::new(codex.path().to_path_buf());
        let api = accounts
            .add_api_key_account(
                "sk-fixture".into(),
                Some("https://fixture.invalid/v1".into()),
                None,
                None,
                None,
            )
            .unwrap();
        let switched =
            switch_account_and_sync_session_provider(&accounts, &sessions, &api.id).unwrap();
        assert!(switched
            .warning
            .as_deref()
            .unwrap()
            .contains("生成图片无法"));
        let mut outcome = super::one_click_repair_session_store(&sessions, &mut |_| {}).unwrap();
        outcome.include_switch_warning(switched.warning);
        assert_eq!(outcome.warnings.len(), 1, "duplicate image warning");
        outcome.include_switch_warning(Some("切号时的独立修复告警".into()));
        let message = super::one_click_repair_message(&outcome);
        assert!(message.contains("生成图片无法"));
        assert!(message.contains("切号时的独立修复告警"));
    }

    #[test]
    fn oauth_api_round_trips_preserve_image_payloads_and_persistent_paths() {
        let storage = tempdir().unwrap();
        let codex = tempdir().unwrap();
        let directory = codex.path().join("sessions");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("round-trip.jsonl");
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let image_url = format!("data:image/png;base64,{png}");
        let values = [
            json!({"type":"session_meta","ordinal":0,"payload":{"id":"round-trip","history_mode":"paginated","model_provider":"openai","cwd":codex.path(),"source":"cli"}}),
            json!({"type":"event_msg","ordinal":1,"payload":{"type":"task_started","turn_id":"turn"}}),
            json!({"type":"response_item","ordinal":2,"payload":{"type":"message","role":"user","id":"user-image","content":[
                {"type":"input_text","text":"Keep this attachment"},
                {"type":"input_image","image_url":image_url}
            ]}}),
            json!({"type":"event_msg","ordinal":3,"payload":{"type":"item_completed","item":{"type":"UserMessage","id":"user-image","content":[
                {"type":"text","text":"Keep this attachment"},
                {"type":"local_image","path":"/missing/codex-clipboard.png"}
            ]}}}),
            json!({"type":"turn_context","ordinal":4,"payload":{"model":"gpt-5.6-sol"}}),
            json!({"type":"event_msg","ordinal":5,"payload":{"type":"task_complete","turn_id":"turn"}}),
        ];
        std::fs::write(
            &path,
            values
                .iter()
                .map(|value| format!("{value}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let accounts = AccountStore::new(storage.path().to_path_buf(), codex.path().to_path_buf());
        let sessions = SessionStore::new(codex.path().to_path_buf());
        let import_oauth = |email: &str| {
            accounts.import_from_json(&json!({
                "email":email, "tokens":{"access_token":format!("fixture-{email}"),"id_token":"fixture","refresh_token":"fixture"}
            }).to_string()).unwrap().remove(0)
        };
        let first = import_oauth("first@example.com");
        let second = import_oauth("second@example.com");
        let api = accounts
            .add_api_key_account(
                "sk-fixture".to_string(),
                Some("https://fixture.invalid/v1".to_string()),
                Some("Fixture API".to_string()),
                None,
                None,
            )
            .unwrap();
        let other_api = accounts
            .add_api_key_account(
                "sk-other-fixture".to_string(),
                Some("https://other-fixture.invalid/v1".to_string()),
                Some("Other Fixture API".to_string()),
                None,
                None,
            )
            .unwrap();
        // 覆盖纯 API、绑定 OAuth 的 API，以及返回不同 OAuth 账号后的重复切换。
        for round in 0..3 {
            accounts
                .update_api_key_bound_oauth_account(&api.id, None, false)
                .unwrap();
            for (account, binding) in [
                (&first, None),
                (&api, None),
                (&other_api, None),
                (&second, None),
                (&api, Some(first.id.clone())),
                (&first, None),
            ] {
                if let Some(bound_id) = binding {
                    accounts
                        .update_api_key_bound_oauth_account(&api.id, Some(bound_id), false)
                        .unwrap();
                }
                if super::codex_home_needs_config_reset_before_switch(codex.path()) {
                    reset_codex_config_toml_in(codex.path()).unwrap();
                }
                let switched =
                    switch_account_and_sync_session_provider(&accounts, &sessions, &account.id)
                        .unwrap();
                assert!(switched.warning.is_none(), "{:?}", switched.warning);
                if account.auth_mode.as_deref() == Some("apikey") {
                    let outcome =
                        super::one_click_repair_session_store(&sessions, &mut |_| {}).unwrap();
                    assert_eq!(outcome.session_count, 1);
                    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
                }
                let updated: Vec<serde_json::Value> = std::fs::read_to_string(&path)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert_eq!(updated.len(), values.len(), "round {round}");
                assert_eq!(updated[2], values[2], "inline image and user text");
                let provider = sessions.read_target_provider().unwrap();
                assert_eq!(updated[0]["payload"]["model_provider"], provider);
                let model = updated[4]["payload"]["model"].as_str().unwrap();
                if account.auth_mode.as_deref() == Some("apikey") {
                    assert!(model.starts_with(&format!("{provider}/")));
                } else {
                    assert!(!model.contains('/'), "OAuth retains an API model: {model}");
                }
                assert_eq!(
                    updated[3]["payload"]["item"]["content"][0],
                    values[3]["payload"]["item"]["content"][0]
                );
                for (index, value) in updated.iter().enumerate() {
                    assert_eq!(value["ordinal"], values[index]["ordinal"]);
                }
                let image = std::path::Path::new(
                    updated[3]["payload"]["item"]["content"][1]["path"]
                        .as_str()
                        .unwrap(),
                );
                assert!(image.starts_with(codex.path().join("generated_images/round-trip")));
                assert_eq!(
                    std::fs::read(image).unwrap(),
                    base64::Engine::decode(&base64::engine::general_purpose::STANDARD, png)
                        .unwrap()
                );
            }
        }
        assert_eq!(
            std::fs::read_dir(codex.path().join("generated_images/round-trip"))
                .unwrap()
                .count(),
            1,
            "repeated switches reuse the persistent file"
        );
    }

    #[test]
    fn oauth_account_switch_preserves_local_sidebar_with_optional_repair_on_or_off() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        use sha2::{Digest, Sha256};
        for (repair_sessions, already_selected) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let storage = tempdir().unwrap();
            let codex = tempdir().unwrap();
            let accounts = AccountStore::new(storage.path().into(), codex.path().into());
            let sessions = SessionStore::new(codex.path().into());
            let token = format!(
                "e30.{}.fixture",
                URL_SAFE_NO_PAD.encode(
                    serde_json::json!({
                        "email": "fixture@example.com",
                        "https://api.openai.com/auth": {
                            "chatgpt_user_id": "new-user", "chatgpt_account_id": "new-account",
                            "chatgpt_plan_type": "pro"
                        }
                    })
                    .to_string()
                )
            );
            let account = accounts
                .import_from_json(
                    &serde_json::json!({
                        "tokens": {"id_token": token, "access_token": token}
                    })
                    .to_string(),
                )
                .unwrap()
                .remove(0);
            let target_owner = format!("{:x}", Sha256::digest(br#"["new-user","new-account"]"#));
            let saved_projects = (0..27)
                .map(|i| {
                    (
                        format!("old-project-{i}"),
                        json!({"name": format!("Project {i}")}),
                    )
                })
                .collect::<serde_json::Map<_, _>>();
            let saved_assignments = (0..56)
                .map(|i| {
                    (
                        format!("old-thread-{i}"),
                        json!({
                            "projectKind": "local", "projectId": format!("old-project-{}", i % 27)
                        }),
                    )
                })
                .collect::<serde_json::Map<_, _>>();
            let original = serde_json::json!({
                "electron-account-renderer-state-v1": {
                    "owner": if already_selected { target_owner.as_str() } else { "old-owner" },
                    "inactive": {"earlier-owner": {"atoms": {}, "globals": {
                        "local-projects": saved_projects,
                        "thread-project-assignments": saved_assignments
                    }}}
                },
                "local-projects": {"saved-project": {"name": "Original project"}},
                "thread-project-assignments": {"saved-thread": {
                    "projectKind": "local", "projectId": "saved-project"
                }}
            });
            let path = codex.path().join(".codex-global-state.json");
            std::fs::write(&path, original.to_string()).unwrap();
            let session_dir = codex.path().join("sessions");
            std::fs::create_dir_all(&session_dir).unwrap();
            let rollout_path = session_dir.join("saved-thread.jsonl");
            let rollout = concat!(
                "{\"type\":\"session_meta\",\"payload\":{\"id\":\"saved-thread\",\"model_provider\":\"previous-provider\"}}\n",
                "{\"type\":\"turn_context\",\"payload\":{\"model\":\"previous-provider/gpt-5.4\"}}\n"
            );
            std::fs::write(&rollout_path, rollout).unwrap();

            let result = super::switch_account_with_session_options(
                &accounts,
                &sessions,
                &account.id,
                repair_sessions,
            )
            .unwrap();
            assert!(result.warning.is_none(), "{:?}", result.warning);
            let state: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let inactive = state["electron-account-renderer-state-v1"]["inactive"]
                .as_object()
                .unwrap();
            let globals = if already_selected {
                assert_eq!(inactive.len(), 1);
                &state
            } else {
                assert_eq!(inactive.len(), 2);
                &inactive[&target_owner]["globals"]
            };
            assert_eq!(globals["local-projects"].as_object().unwrap().len(), 28);
            assert_eq!(
                globals["thread-project-assignments"]
                    .as_object()
                    .unwrap()
                    .len(),
                57
            );
            assert_eq!(
                globals["local-projects"]["saved-project"],
                original["local-projects"]["saved-project"]
            );
            assert_eq!(
                globals["thread-project-assignments"]["saved-thread"],
                original["thread-project-assignments"]["saved-thread"]
            );
            if !repair_sessions {
                assert_eq!(std::fs::read_to_string(rollout_path).unwrap(), rollout);
                assert_eq!(result.synchronized_session_provider_count, 0);
            }
        }
    }

    #[test]
    fn account_switch_synchronizes_existing_session_provider_before_restart() {
        let storage = tempdir().expect("storage tempdir");
        let codex = tempdir().expect("codex tempdir");
        let state =
            rusqlite::Connection::open(codex.path().join("state_5.sqlite")).expect("state db");
        state
            .execute_batch(
                r#"
                    CREATE TABLE threads (
                        id TEXT PRIMARY KEY,
                        model_provider TEXT NOT NULL
                    );
                    INSERT INTO threads (id, model_provider) VALUES ('existing-session', 'openai');
                "#,
            )
            .expect("state schema");
        drop(state);
        let account_store =
            AccountStore::new(storage.path().to_path_buf(), codex.path().to_path_buf());
        let session_store = SessionStore::new(codex.path().to_path_buf());
        let account = account_store
            .add_api_key_account(
                "sk-local-proxy-test".to_string(),
                Some("http://127.0.0.1:17877/v1".to_string()),
                Some("CLIProxyAPI".to_string()),
                None,
                None,
            )
            .expect("add api account");

        let result =
            switch_account_and_sync_session_provider(&account_store, &session_store, &account.id)
                .expect("switch and synchronize");

        assert_eq!(result.account.id, account.id);
        assert_eq!(result.synchronized_session_provider_count, 1);
        assert!(result.warning.is_none());
        let provider = rusqlite::Connection::open(codex.path().join("state_5.sqlite"))
            .expect("reopen state db")
            .query_row(
                "SELECT model_provider FROM threads WHERE id = 'existing-session'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("read synchronized provider");
        assert_eq!(provider, "cliproxyapi");
    }

    #[test]
    fn successful_reset_credit_consume_keeps_refresh_failure_as_warning() {
        let result =
            super::reset_credit_consume_result(Err::<(), String>("额度刷新网络不可用".to_string()));

        assert_eq!(
            result.quota_refresh_error.as_deref(),
            Some("额度刷新网络不可用")
        );
    }

    #[test]
    fn quota_monitoring_is_always_enabled() {
        assert!(super::CodexSwitcherSettings::default().monitor_quota);
        assert!(super::CodexSwitcherSettings::default().show_additional_quota_windows);

        let settings = super::CodexSwitcherSettings {
            monitor_quota: false,
            ..Default::default()
        };
        assert!(settings.normalized().monitor_quota);
    }

    #[test]
    fn token_keeper_is_enabled_by_default_and_can_be_disabled() {
        assert!(super::CodexSwitcherSettings::default().token_keeper_enabled);
        let settings = super::CodexSwitcherSettings {
            token_keeper_enabled: false,
            ..Default::default()
        };
        assert!(!settings.token_keeper_enabled);
    }

    #[test]
    fn model_endpoint_preserves_provider_prefix_and_avoids_duplicate_suffix() {
        assert_eq!(
            super::codex_models_endpoint(Some("https://relay.example/sub2api/"))
                .expect("models endpoint"),
            "https://relay.example/sub2api/models"
        );
        assert_eq!(
            super::codex_models_endpoint(Some("https://relay.example/v1/models?cache=1"))
                .expect("existing models endpoint"),
            "https://relay.example/v1/models"
        );
        assert!(super::codex_models_endpoint(Some("file:///tmp/models")).is_err());
    }

    #[test]
    fn model_list_parser_supports_openai_and_compatible_payloads() {
        let standard = parse_codex_api_key_models(
            r#"{"object":"list","data":[{"id":"gpt-5.6-sol","owned_by":"custom"},{"id":"gpt-5.5"},{"id":"gpt-5.5"}]}"#,
        )
        .expect("standard model response");
        assert_eq!(
            standard,
            vec![
                CodexApiKeyModel {
                    id: "gpt-5.5".to_string(),
                    owned_by: None,
                    input_modalities: None,
                    reasoning: None,
                },
                CodexApiKeyModel {
                    id: "gpt-5.6-sol".to_string(),
                    owned_by: Some("custom".to_string()),
                    input_modalities: None,
                    reasoning: None,
                },
            ]
        );

        let compatible = parse_codex_api_key_models(
            r#"{"models":["model-b",{"name":"model-a","ownedBy":"relay"}]}"#,
        )
        .expect("compatible model response");
        assert_eq!(compatible[0].id, "model-a");
        assert_eq!(compatible[0].owned_by.as_deref(), Some("relay"));
        assert_eq!(compatible[1].id, "model-b");
        assert!(parse_codex_api_key_models(r#"{"result":[]}"#).is_err());

        let invalid_ids = json!({
            "data": [
                { "id": "x".repeat(super::MAX_API_MODEL_ID_CHARS + 1) },
                { "id": "invalid\nmodel" }
            ]
        });
        assert!(parse_codex_api_key_models(&invalid_ids.to_string())
            .expect("invalid ids are ignored")
            .is_empty());
    }

    #[test]
    fn relay_balance_endpoints_preserve_prefix_and_remove_v1_once() {
        let endpoints = super::codex_relay_balance_endpoints(Some(
            "https://relay.example/prefix/v1/?ignored=1#fragment",
        ))
        .expect("balance endpoints");
        assert_eq!(
            endpoints.new_api_status.as_str(),
            "https://relay.example/prefix/api/status"
        );
        assert_eq!(
            endpoints.new_api_usage.as_str(),
            "https://relay.example/prefix/api/usage/token/"
        );
        assert_eq!(
            endpoints.new_api_billing_subscription.as_str(),
            "https://relay.example/prefix/dashboard/billing/subscription"
        );
        assert_eq!(
            endpoints.new_api_billing_usage.as_str(),
            "https://relay.example/prefix/dashboard/billing/usage"
        );
        assert_eq!(
            endpoints.sub2api_usage.as_str(),
            "https://relay.example/prefix/v1/usage"
        );
        assert!(endpoints.insecure_http_origin.is_none());
        assert!(super::codex_relay_balance_endpoints(Some("file:///tmp/v1")).is_err());
        assert!(super::codex_relay_balance_endpoints(Some("  ")).is_err());
    }

    #[test]
    fn remote_http_balance_requires_explicit_confirmation_but_loopback_does_not() {
        for base_url in [
            "http://localhost:18787/v1",
            "http://LOCALHOST:18787/v1",
            "http://127.0.0.1:18787/v1",
            "http://127.255.255.254:18787/v1",
            "http://[::1]:18787/v1",
        ] {
            let endpoints = super::codex_relay_balance_endpoints(Some(base_url))
                .expect("loopback balance endpoints");
            assert!(endpoints.insecure_http_origin.is_none(), "{base_url}");
            assert!(super::ensure_balance_transport_allowed(&endpoints, None).is_ok());
        }

        for (base_url, expected_origin) in [
            ("http://RELAY.EXAMPLE:80/v1", "http://relay.example"),
            (
                "http://localhost.evil.example/v1",
                "http://localhost.evil.example",
            ),
            ("http://192.168.1.8:18787/v1", "http://192.168.1.8:18787"),
            ("http://126.255.255.255/v1", "http://126.255.255.255"),
            ("http://128.0.0.1/v1", "http://128.0.0.1"),
            ("http://[2001:db8::1]/v1", "http://[2001:db8::1]"),
        ] {
            let endpoints = super::codex_relay_balance_endpoints(Some(base_url))
                .expect("remote HTTP balance endpoints");
            let required_origin = endpoints
                .insecure_http_origin
                .as_deref()
                .expect("remote HTTP origin");
            assert_eq!(required_origin, expected_origin);
            let error = super::ensure_balance_transport_allowed(&endpoints, None)
                .expect_err("remote HTTP requires confirmation");
            assert!(error.starts_with("INSECURE_HTTP_CONFIRM_REQUIRED:"));
            assert!(super::ensure_balance_transport_allowed(
                &endpoints,
                Some("http://different.example")
            )
            .is_err());
            assert!(
                super::ensure_balance_transport_allowed(&endpoints, Some(required_origin)).is_ok()
            );
        }

        let https = super::codex_relay_balance_endpoints(Some("https://relay.example/v1"))
            .expect("HTTPS balance endpoints");
        assert!(super::ensure_balance_transport_allowed(&https, None).is_ok());
    }

    #[test]
    fn new_api_balance_parser_uses_dynamic_quota_unit_and_handles_unlimited() {
        let status = r#"{"success":true,"data":{"quota_per_unit":"250000","quota_display_type":"USD","usd_exchange_rate":7.3}}"#;
        let settings = super::parse_new_api_quota_settings(status).expect("quota settings");
        assert_eq!(settings.quota_per_unit, 250_000.0);
        assert_eq!(settings.display_type, super::NewApiQuotaDisplayType::Usd);

        let balance = super::parse_new_api_balance(
            r#"{"code":true,"data":{"object":"token_usage","name":"Codex","total_granted":750000,"total_used":250000,"total_available":500000,"unlimited_quota":false}}"#,
            settings,
        )
        .expect("new api balance");
        assert_eq!(balance.provider, "new_api");
        assert_eq!(balance.balance_kind, "key_quota");
        assert_eq!(balance.available_amount, Some(2.0));
        assert_eq!(balance.used_amount, Some(1.0));
        assert_eq!(balance.total_amount, Some(3.0));
        assert_eq!(balance.plan_name.as_deref(), Some("Codex"));

        let unlimited = super::parse_new_api_balance(
            r#"{"data":{"object":"token_usage","unlimited_quota":true}}"#,
            settings,
        )
        .expect("unlimited new api balance");
        assert!(unlimited.unlimited);
        assert_eq!(unlimited.balance_kind, "unlimited");
        assert_eq!(unlimited.available_amount, None);
    }

    #[test]
    fn new_api_balance_parser_honors_cny_and_token_display_modes() {
        let cny_settings = super::parse_new_api_quota_settings(
            r#"{"data":{"quota_per_unit":500000,"quota_display_type":"CNY","usd_exchange_rate":7.3}}"#,
        )
        .expect("CNY settings");
        let cny = super::parse_new_api_balance(
            r#"{"data":{"object":"token_usage","total_granted":1000000,"total_used":0,"total_available":1000000}}"#,
            cny_settings,
        )
        .expect("CNY balance");
        assert_eq!(cny.currency, "CNY");
        assert!((cny.available_amount.expect("CNY amount") - 14.6).abs() < 1e-9);

        let token_settings = super::parse_new_api_quota_settings(
            r#"{"data":{"quota_per_unit":500000,"quota_display_type":"TOKENS"}}"#,
        )
        .expect("token settings");
        let tokens = super::parse_new_api_balance(
            r#"{"data":{"object":"token_usage","total_granted":1000000,"total_used":250000,"total_available":750000}}"#,
            token_settings,
        )
        .expect("token balance");
        assert_eq!(tokens.currency, "TOKENS");
        assert_eq!(tokens.available_amount, Some(750_000.0));
    }

    #[test]
    fn new_api_account_balance_parser_subtracts_historical_usage() {
        let usd_settings = super::parse_new_api_quota_settings(
            r#"{"data":{"quota_per_unit":500000,"quota_display_type":"USD"}}"#,
        )
        .expect("USD settings");
        let balance = super::parse_new_api_account_balance(
            r#"{"object":"billing_subscription","hard_limit_usd":300}"#,
            r#"{"object":"list","total_usage":17441}"#,
            usd_settings,
        )
        .expect("new api account balance");
        assert_eq!(balance.provider, "new_api");
        assert_eq!(balance.balance_kind, "wallet");
        assert!((balance.available_amount.expect("available") - 125.59).abs() < 1e-9);
        assert!((balance.used_amount.expect("used") - 174.41).abs() < 1e-9);
        assert_eq!(balance.total_amount, Some(300.0));
        assert!(!balance.unlimited);

        assert!(super::parse_new_api_account_balance(
            r#"{"hard_limit_usd":100000000}"#,
            r#"{"total_usage":0}"#,
            usd_settings,
        )
        .is_err());

        let token_settings = super::parse_new_api_quota_settings(
            r#"{"data":{"quota_per_unit":500000,"quota_display_type":"TOKENS"}}"#,
        )
        .expect("token settings");
        let tokens = super::parse_new_api_account_balance(
            r#"{"hard_limit_usd":100000000}"#,
            r#"{"total_usage":2500000000}"#,
            token_settings,
        )
        .expect("legitimate token balance");
        assert_eq!(tokens.currency, "TOKENS");
        assert_eq!(tokens.available_amount, Some(75_000_000.0));
    }

    #[test]
    fn sub2api_balance_parser_distinguishes_wallet_quota_and_subscription() {
        let wallet = super::parse_sub2api_balance(
            r#"{"mode":"unrestricted","isValid":true,"planName":"钱包余额","balance":12.5,"remaining":12.5,"unit":"USD"}"#,
        )
        .expect("wallet balance");
        assert_eq!(wallet.balance_kind, "wallet");
        assert_eq!(wallet.available_amount, Some(12.5));

        let quota = super::parse_sub2api_balance(
            r#"{"mode":"quota_limited","isValid":true,"quota":{"limit":"20","used":7.5,"remaining":12.5,"unit":"USD"}}"#,
        )
        .expect("key quota");
        assert_eq!(quota.balance_kind, "key_quota");
        assert_eq!(quota.available_amount, Some(12.5));
        assert_eq!(quota.used_amount, Some(7.5));
        assert_eq!(quota.total_amount, Some(20.0));

        let subscription = super::parse_sub2api_balance(
            r#"{"mode":"unrestricted","isValid":true,"planName":"Pro","remaining":3.25,"unit":"USD","subscription":{}}"#,
        )
        .expect("subscription balance");
        assert_eq!(subscription.balance_kind, "subscription");
        assert_eq!(subscription.available_amount, Some(3.25));

        let unlimited = super::parse_sub2api_balance(
            r#"{"mode":"unrestricted","isValid":true,"planName":"Unlimited","remaining":-1,"unit":"USD"}"#,
        )
        .expect("unlimited subscription");
        assert!(unlimited.unlimited);
        assert_eq!(unlimited.balance_kind, "unlimited");
        assert_eq!(unlimited.available_amount, None);

        assert!(super::parse_sub2api_balance(
            r#"{"mode":"quota_limited","isValid":true,"rate_limits":[]}"#
        )
        .is_err());
    }

    #[test]
    fn config_state_failure_restores_existing_or_missing_file_snapshot() {
        let codex = tempdir().expect("codex tempdir");
        let config_path = codex.path().join("config.toml");
        std::fs::write(&config_path, b"model = \"changed\"\n").expect("write changed config");

        let error = rollback_file_on_error::<()>(
            Err("保存账号状态失败".to_string()),
            &config_path,
            Some(b"model = \"original\"\n"),
        )
        .expect_err("surface state failure");
        assert_eq!(error, "保存账号状态失败");
        assert_eq!(
            std::fs::read(&config_path).expect("read restored config"),
            b"model = \"original\"\n"
        );

        std::fs::write(&config_path, b"model = \"new\"\n").expect("write new config");
        rollback_file_on_error::<()>(Err("保存账号状态失败".to_string()), &config_path, None)
            .expect_err("surface state failure for new file");
        assert!(!config_path.exists());
    }

    #[test]
    fn codex_config_editor_round_trips_and_backs_up_supported_files() {
        let codex = tempdir().expect("codex tempdir");
        let missing = read_codex_config_file_from(codex.path(), CodexConfigFileKind::AuthJson)
            .expect("read missing auth");
        assert!(!missing.exists);
        assert_eq!(missing.content, "{}\n");

        let first_auth = r#"{"OPENAI_API_KEY":null,"tokens":{"access_token":"token-1"}}"#;
        let saved =
            write_codex_config_file_to(codex.path(), CodexConfigFileKind::AuthJson, first_auth)
                .expect("save auth");
        assert!(saved.exists);
        assert_eq!(saved.content, first_auth);

        let second_auth = r#"{"OPENAI_API_KEY":"sk-test","tokens":{}}"#;
        write_codex_config_file_to(codex.path(), CodexConfigFileKind::AuthJson, second_auth)
            .expect("replace auth");
        assert_eq!(
            std::fs::read_to_string(codex_config_backup_path(
                codex.path(),
                CodexConfigFileKind::AuthJson
            ))
            .expect("read auth backup"),
            first_auth
        );

        let config = "model_provider = \"openai\"\n";
        write_codex_config_file_to(codex.path(), CodexConfigFileKind::ConfigToml, config)
            .expect("save config");
        assert_eq!(
            std::fs::read_to_string(codex.path().join("config.toml")).expect("read config"),
            config
        );
    }

    #[test]
    fn codex_config_reset_restores_baseline_and_delete_removes_file() {
        let codex = tempdir().expect("codex tempdir");
        let config_path = codex.path().join("config.toml");
        std::fs::write(&config_path, "model_provider = \"custom\"\n").expect("write custom config");

        let restored = reset_codex_config_toml_in(codex.path()).expect("restore baseline config");
        let content = std::fs::read_to_string(&config_path).expect("read restored config");
        assert!(restored.exists);
        assert_eq!(restored.content, content);
        assert!(content.contains("model_provider = \"openai\""));
        #[cfg(target_os = "macos")]
        {
            let normalized_home = codex.path().to_string_lossy().replace('\\', "/");
            assert!(content.contains("[plugins.\"browser@openai-bundled\"]"));
            assert!(content.contains(&format!("CODEX_HOME = \"{}\"", normalized_home)));
            assert!(!content.contains("__CODEX_HOME__"));
        }
        content
            .parse::<toml_edit::Document>()
            .expect("restored baseline remains valid TOML");

        assert!(delete_codex_config_toml_from(codex.path()).expect("delete restored config"));
        assert!(!config_path.exists());
        assert!(!delete_codex_config_toml_from(codex.path()).expect("delete missing config"));
    }

    #[test]
    fn resetting_config_without_session_repair_keeps_rollouts_and_database_untouched() {
        let home = tempdir().unwrap();
        let sessions = home.path().join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        let path = sessions.join("old.jsonl");
        let original =
            "{\"type\":\"session_meta\",\"payload\":{\"model_provider\":\"opencodex\"}}\n";
        std::fs::write(&path, original).unwrap();
        let database = home.path().join("state_5.sqlite");
        std::fs::write(&database, b"untouched database fixture").unwrap();
        std::fs::write(
            home.path().join("config.toml"),
            "model_provider = 'opencodex'\n",
        )
        .unwrap();
        let reset =
            super::reset_codex_config_toml_with_session_options(home.path(), false).unwrap();
        assert!(!reset.content.contains("opencodex"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
        assert_eq!(
            std::fs::read(database).unwrap(),
            b"untouched database fixture"
        );
        let outcome = super::repair_sessions_on_switch(
            &SessionStore::new(home.path().to_path_buf()),
            &mut |_| panic!("disabled repair must not report repair progress"),
            false,
        )
        .unwrap();
        assert_eq!(outcome.session_count, 0);
        assert!(outcome.warnings.is_empty());
    }

    #[test]
    fn config_reset_removes_empty_catalog_and_stale_integration_artifacts() {
        let home = tempdir().unwrap();
        let other = tempdir().unwrap();
        std::fs::write(
            other.path().join("config.toml"),
            "model_provider = 'opencodex'\n",
        )
        .unwrap();
        std::fs::write(
            home.path().join("config.toml"),
            "model_provider = 'opencodex'\nmodel_catalog_json = 'empty.json'\n",
        )
        .unwrap();
        std::fs::write(home.path().join("empty.json"), r#"{"models":[]}"#).unwrap();
        std::fs::write(home.path().join("opencodex-journal.json"), "old routing").unwrap();
        std::fs::write(home.path().join("opencodex.config.toml"), "old profile").unwrap();
        std::fs::create_dir(home.path().join("sessions")).unwrap();
        std::fs::write(
            home.path().join("sessions/old.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"model_provider\":\"opencodex\"}}\n",
        )
        .unwrap();
        let reset = reset_codex_config_toml_in(home.path()).unwrap();
        assert!(!reset.content.contains("model_catalog_json"));
        assert!(!reset.content.contains("opencodex"));
        assert!(!home.path().join("opencodex-journal.json").exists());
        assert!(!home.path().join("opencodex.config.toml").exists());
        assert!(home.path().join("empty.json").exists());
        assert!(
            std::fs::read_to_string(home.path().join("sessions/old.jsonl"))
                .unwrap()
                .contains("openai")
        );
        assert_eq!(
            std::fs::read_to_string(other.path().join("config.toml")).unwrap(),
            "model_provider = 'opencodex'\n"
        );
        std::fs::write(home.path().join("config.toml"), "[broken").unwrap();
        assert!(reset_codex_config_toml_in(home.path()).is_ok());
    }

    #[test]
    fn codex_config_editor_rejects_invalid_content_and_formats_json() {
        let codex = tempdir().expect("codex tempdir");
        assert!(write_codex_config_file_to(
            codex.path(),
            CodexConfigFileKind::AuthJson,
            "{invalid"
        )
        .is_err());
        assert!(
            write_codex_config_file_to(codex.path(), CodexConfigFileKind::AuthJson, "null")
                .is_err()
        );
        assert!(write_codex_config_file_to(
            codex.path(),
            CodexConfigFileKind::ConfigToml,
            "model_provider = ["
        )
        .is_err());
        assert!(!codex.path().join("auth.json").exists());
        assert!(!codex.path().join("config.toml").exists());

        let formatted = format_codex_config_content(
            CodexConfigFileKind::AuthJson,
            r#"{"tokens":{"access_token":"token-1"}}"#,
        )
        .expect("format auth");
        assert!(formatted.contains("\n  \"tokens\": {"));
        assert!(formatted.ends_with('\n'));
        assert!(CodexConfigFileKind::parse("other.json").is_err());
    }

    #[test]
    fn backup_restore_target_accepts_known_backup_roots() {
        assert_eq!(
            backup_entry_restore_target("codex/sessions/2026/session.jsonl"),
            Some(default_codex_home().join("sessions/2026/session.jsonl"))
        );
        assert_eq!(
            backup_entry_restore_target("codex/session_index.jsonl"),
            Some(default_codex_home().join("session_index.jsonl"))
        );
        assert_eq!(
            backup_entry_restore_target("codex/session-trash/session.jsonl"),
            Some(codex_session_trash_dir(&default_codex_home()).join("session.jsonl"))
        );
        assert_eq!(
            backup_entry_restore_target(
                "codex/generated_images/session-id/exec-11111111-2222-4333-8444-555555555555.png"
            ),
            Some(
                default_codex_home().join(
                    "generated_images/session-id/exec-11111111-2222-4333-8444-555555555555.png"
                )
            )
        );
        assert_eq!(
            backup_entry_restore_target("data/accounts.json"),
            Some(switcher_data_dir().join("accounts.json"))
        );
        assert_eq!(
            backup_entry_restore_target("data/statistics/usage_logs.json"),
            Some(switcher_data_dir().join("statistics/usage_logs.json"))
        );
        assert_eq!(
            backup_entry_restore_target("data/statistics/usage.sqlite"),
            Some(switcher_data_dir().join("statistics/usage.sqlite"))
        );
    }

    #[test]
    fn session_backup_restore_automatically_repairs_desktop_visibility() {
        let codex = tempdir().expect("codex tempdir");
        std::fs::create_dir_all(codex.path().join("sqlite")).expect("sqlite dir");
        std::fs::write(
            codex.path().join("config.toml"),
            "model_provider = \"openai\"\n",
        )
        .expect("write config");
        let state =
            rusqlite::Connection::open(codex.path().join("state_5.sqlite")).expect("state db");
        state
            .execute_batch(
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
                        preview TEXT NOT NULL DEFAULT '',
                        archived INTEGER NOT NULL DEFAULT 0
                    );
                "#,
            )
            .expect("state schema");
        drop(state);
        let catalog = rusqlite::Connection::open(codex.path().join("sqlite/codex-dev.db"))
            .expect("catalog db");
        catalog
            .execute_batch(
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
            )
            .expect("catalog schema");
        drop(catalog);

        let archive_dir = tempdir().expect("archive tempdir");
        let zip_path = archive_dir.path().join("sessions.zip");
        let file = std::fs::File::create(&zip_path).expect("create session zip");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        zip.start_file(
            "codex/sessions/2026/07/01/rollout-session-restored.jsonl",
            options,
        )
        .expect("start session entry");
        zip.write_all(
            concat!(
                r#"{"timestamp":"2026-07-01T08:30:00Z","type":"session_meta","payload":{"id":"session-restored","timestamp":"2026-07-01T08:30:00Z","cwd":"/tmp/demo","cli_version":"0.130.0","source":"vscode","model_provider":"legacy"}}"#,
                "\n",
                r#"{"timestamp":"2026-07-01T08:31:00Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"恢复后自动显示"}]}}"#,
                "\n"
            )
            .as_bytes(),
        )
        .expect("write session entry");
        zip.finish().expect("finish session zip");

        let result = super::restore_codex_switcher_session_backup_to(&zip_path, codex.path())
            .expect("restore and repair");

        assert!(result.restored);
        assert!(result.visibility_repaired);
        assert!(result.warning.is_none());
        let visibility = result.visibility.expect("visibility summary");
        assert_eq!(visibility.verified_visible_session_count, 1);
        assert!(visibility.desktop_reload_required);
        let state = rusqlite::Connection::open(codex.path().join("state_5.sqlite"))
            .expect("open repaired state");
        let state_count = state
            .query_row(
                "SELECT COUNT(*) FROM threads WHERE id = 'session-restored' AND model_provider = 'openai' AND preview <> ''",
                [],
                |row| row.get::<_, usize>(0),
            )
            .expect("state count");
        assert_eq!(state_count, 1);
        let catalog = rusqlite::Connection::open(codex.path().join("sqlite/codex-dev.db"))
            .expect("open repaired catalog");
        let catalog_count = catalog
            .query_row(
                "SELECT COUNT(*) FROM local_thread_catalog WHERE host_id = 'local' AND thread_id = 'session-restored' AND missing_candidate = 0",
                [],
                |row| row.get::<_, usize>(0),
            )
            .expect("catalog count");
        assert_eq!(catalog_count, 1);
    }

    #[test]
    fn backup_restore_target_rejects_unsafe_paths() {
        for name in [
            "/tmp/evil.jsonl",
            "codex/sessions/../../evil.jsonl",
            "codex/session-trash//evil.jsonl",
            "data/../config.toml",
            "data/acp-chat/chats.sqlite",
            "data/ACP-CHAT/profiles/example/config.toml",
            "backup.json",
        ] {
            assert_eq!(backup_entry_restore_target(name), None);
        }
    }

    #[test]
    fn default_backup_excludes_managed_instance_data_and_safety_backups() {
        let root = tempdir().expect("backup root");
        let archive_dir = tempdir().expect("archive root");
        std::fs::create_dir_all(root.path().join("data")).expect("data dir");
        std::fs::create_dir_all(root.path().join("acp-chat")).expect("ACP dir");
        std::fs::write(root.path().join("acp-chat/chats.sqlite"), b"chat").expect("write ACP data");
        std::fs::create_dir_all(root.path().join("instances/custom/codex-home/sessions"))
            .expect("instance sessions");
        std::fs::create_dir_all(root.path().join("config-backups/custom"))
            .expect("config backup dir");
        std::fs::write(root.path().join("data/settings.json"), b"{}")
            .expect("write included settings");
        std::fs::write(root.path().join("data/codex-instances.json"), b"[]")
            .expect("write instance registry");
        std::fs::write(
            root.path()
                .join("instances/custom/codex-home/sessions/custom.jsonl"),
            b"custom session",
        )
        .expect("write custom session");
        std::fs::write(
            root.path().join("config-backups/custom/config.toml"),
            b"custom",
        )
        .expect("write custom safety backup");

        let zip_path = archive_dir.path().join("default-data.zip");
        let file = std::fs::File::create(&zip_path).expect("create zip");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::FileOptions::default();
        add_directory_to_backup_zip(
            &mut zip,
            root.path(),
            root.path(),
            "data",
            &default_backup_excluded_paths(root.path()),
            options,
        )
        .expect("add default data");
        zip.finish().expect("finish zip");

        let file = std::fs::File::open(&zip_path).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("read zip");
        let names = (0..archive.len())
            .map(|index| {
                archive
                    .by_index(index)
                    .expect("zip entry")
                    .name()
                    .to_string()
            })
            .collect::<Vec<_>>();
        assert!(names.contains(&"data/data/settings.json".to_string()));
        assert!(!names.iter().any(|name| name.contains("instances/custom")));
        assert!(!names
            .iter()
            .any(|name| name.contains("codex-instances.json")));
        assert!(!names.iter().any(|name| name.contains("config-backups")));
        assert!(!names.iter().any(|name| name.contains("acp-chat")));
    }

    #[test]
    fn manual_session_backup_exposes_its_source_instance() {
        let directory = tempdir().expect("session backup dir");
        let zip_path = directory.path().join("session.zip");
        let file = std::fs::File::create(&zip_path).expect("create zip");
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("backup.json", zip::write::FileOptions::default())
            .expect("start manifest");
        zip.write_all(
            r#"{"backupMode":"manual","sourceInstance":{"id":"instance-demo","name":"工作实例"}}"#
                .as_bytes(),
        )
        .expect("write manifest");
        zip.finish().expect("finish zip");

        let info =
            enrich_session_backup_file_info(backup_file_info(&zip_path).expect("read backup info"));
        assert!(info.manual);
        assert_eq!(info.source_instance_id.as_deref(), Some("instance-demo"));
        assert_eq!(info.source_instance_name.as_deref(), Some("工作实例"));
    }

    #[test]
    fn malformed_backup_is_rejected_before_live_files_are_replaced() {
        let live_account_database = switcher_account_dir().join("accounts.json");
        std::fs::create_dir_all(
            live_account_database
                .parent()
                .expect("live account database parent"),
        )
        .expect("create live account directory");
        let original = br#"{"accounts":[],"current_account_id":null}"#;
        std::fs::write(&live_account_database, original).expect("write live account database");

        let temp = tempdir().expect("backup tempdir");
        let zip_path = temp.path().join("malformed-backup.zip");
        let file = std::fs::File::create(&zip_path).expect("create backup zip");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o600);
        zip.start_file("data/account/accounts.json", options)
            .expect("start malformed account entry");
        zip.write_all(b"{not-json")
            .expect("write malformed account entry");
        zip.finish().expect("finish malformed backup");

        let file = std::fs::File::open(&zip_path).expect("open malformed backup");
        let mut archive = zip::ZipArchive::new(file).expect("read malformed backup");
        let mut prepared =
            prepare_backup_archive_files_with(&mut archive, backup_entry_restore_target)
                .expect("stage malformed backup");
        let error = validate_prepared_switcher_backup(&mut prepared)
            .expect_err("reject malformed account database");
        assert!(error.contains("备份账号库无效"));
        assert_eq!(
            std::fs::read(&live_account_database).expect("read live account database"),
            original
        );
        let _ = std::fs::remove_dir_all(switcher_data_dir());
    }

    #[test]
    fn legacy_session_trash_backup_skips_shadowed_files_only() {
        let temp = tempdir().expect("backup tempdir");
        let legacy = temp.path().join("legacy-trash");
        let shadow = temp.path().join("new-trash");
        std::fs::create_dir_all(legacy.join("nested")).expect("legacy nested dir");
        std::fs::create_dir_all(shadow.join("nested")).expect("shadow nested dir");
        std::fs::write(legacy.join("nested").join("keep.jsonl"), "{}").expect("legacy keep");
        std::fs::write(legacy.join("nested").join("duplicate.jsonl"), "legacy")
            .expect("legacy duplicate");
        std::fs::write(shadow.join("nested").join("duplicate.jsonl"), "new")
            .expect("shadow duplicate");

        let zip_path = temp.path().join("backup.zip");
        let file = std::fs::File::create(&zip_path).expect("create zip");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        super::add_directory_to_backup_zip_skipping_shadow(
            &mut zip,
            &legacy,
            &legacy,
            &shadow,
            "codex/session-trash",
            options,
        )
        .expect("write legacy trash");
        zip.finish().expect("finish zip");

        let file = std::fs::File::open(zip_path).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("read zip");
        let mut names = (0..archive.len())
            .map(|index| {
                archive
                    .by_index(index)
                    .expect("zip entry")
                    .name()
                    .to_string()
            })
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, vec!["codex/session-trash/nested/keep.jsonl"]);
    }

    #[test]
    fn codex_generated_images_are_included_in_session_backup() {
        let codex = tempdir().expect("codex tempdir");
        let image = codex
            .path()
            .join("generated_images/session-id/exec-image.png");
        std::fs::create_dir_all(image.parent().expect("image parent")).expect("image dir");
        std::fs::write(&image, b"png").expect("image file");
        let zip_dir = tempdir().expect("zip tempdir");
        let zip_path = zip_dir.path().join("backup.zip");
        let file = std::fs::File::create(&zip_path).expect("create zip");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        let mut progress = |_: u8, _: &str| {};

        super::add_codex_sessions_to_backup_zip_from(
            &mut zip,
            options,
            &mut progress,
            codex.path(),
        )
        .expect("backup sessions and images");
        zip.finish().expect("finish zip");

        let file = std::fs::File::open(zip_path).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("read zip");
        assert!(archive
            .by_name("codex/generated_images/session-id/exec-image.png")
            .is_ok());
    }

    #[test]
    fn codex_session_backup_summary_counts_legacy_trash_fallback_files() {
        let codex = tempdir().expect("codex tempdir");
        let primary = codex_session_trash_dir(codex.path());
        let legacy = codex.path().join(".codex-switcher").join("session-trash");
        std::fs::create_dir_all(primary.join("nested")).expect("primary nested dir");
        std::fs::create_dir_all(legacy.join("nested")).expect("legacy nested dir");
        std::fs::write(primary.join("primary.jsonl"), "{}").expect("primary file");
        std::fs::write(primary.join("nested").join("duplicate.jsonl"), "new")
            .expect("primary duplicate");
        std::fs::write(legacy.join("moved.jsonl"), "{}").expect("legacy moved file");
        std::fs::write(legacy.join("nested").join("keep.jsonl"), "{}").expect("legacy keep");
        std::fs::write(legacy.join("nested").join("duplicate.jsonl"), "legacy")
            .expect("legacy duplicate");

        let summary = super::codex_session_backup_summary(codex.path());

        assert_eq!(
            summary
                .get("trashedSessionFiles")
                .and_then(serde_json::Value::as_u64),
            Some(4)
        );
        assert_eq!(
            summary
                .get("generatedImageFiles")
                .and_then(serde_json::Value::as_u64),
            Some(0)
        );
        assert!(primary.join("moved.jsonl").is_file());
    }

    #[test]
    fn parse_quota_keeps_reset_credit_details() {
        let quota = parse_codex_quota(json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 12,
                    "limit_window_seconds": 18_000,
                    "reset_at": 1_785_000_000
                },
                "secondary_window": {
                    "used_percent": 33,
                    "limit_window_seconds": 604_800,
                    "reset_at": 1_786_000_000
                }
            },
            "rate_limit_reset_credits": {
                "available_count": 2,
                "credits": [
                    {
                        "id": "credit-1",
                        "status": "available",
                        "granted_at": 1_785_100_000,
                        "expires_at": 4_102_444_800_i64
                    },
                    {
                        "creditId": "credit-2",
                        "state": "redeemed",
                        "grantedAt": "2026-07-01T00:00:00Z",
                        "expiresAt": 4_102_531_200_000_i64,
                        "redeemedAt": 1_785_200_000
                    }
                ]
            }
        }));

        assert_eq!(quota.reset_credits_available, Some(2));
        assert_eq!(quota.reset_credits.len(), 2);
        assert_eq!(quota.reset_credits[0].id.as_deref(), Some("credit-1"));
        assert_eq!(quota.reset_credits[0].status.as_deref(), Some("available"));
        assert_eq!(quota.reset_credits[1].id.as_deref(), Some("credit-2"));
        assert_eq!(quota.reset_credits[1].status.as_deref(), Some("redeemed"));
        assert_eq!(quota.reset_credits[1].granted_at, Some(1_782_864_000));
        assert_eq!(quota.reset_credits[1].expires_at, Some(4_102_531_200));
        assert_eq!(quota.reset_credits_next_expires_at, Some(4_102_444_800));
    }

    #[test]
    fn parse_quota_treats_null_windows_as_absent() {
        let quota = parse_codex_quota(json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 1,
                    "limit_window_seconds": 604_800,
                    "reset_at": 1_786_000_000
                },
                "secondary_window": null
            }
        }));

        assert_eq!(quota.hourly_window_present, Some(true));
        assert_eq!(quota.hourly_window_minutes, Some(10_080));
        assert_eq!(quota.weekly_window_present, Some(false));
        assert_eq!(quota.weekly_window_minutes, None);
        assert_eq!(quota.weekly_reset_time, None);

        let empty = parse_codex_quota(json!({
            "rate_limit": {
                "primary_window": null,
                "secondary_window": null
            }
        }));
        assert_eq!(empty.hourly_window_present, Some(false));
        assert_eq!(empty.weekly_window_present, Some(false));
    }
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(api_service::ApiServiceProcessState::default())
        .manage(acp::AcpState::default())
        .manage(api_service::ApiServiceDownloadState::default())
        .manage(api_service::ApiServiceOperationState::default())
        .manage(app_update::AppUpdateDownloadState::default())
        .manage(push::PushRuntimeState::default())
        .setup(|app| {
            let opencodex_backend = opencodex::OpenCodexBackend::new(app.handle().clone())
                .map_err(std::io::Error::other)?;
            app.manage(Arc::new(opencodex_backend));
            app_update::confirm_update_restart(app.handle());
            start_startup_maintenance(app.handle().clone());
            push::start_push_scheduler(app.handle().clone());
            extensions::start_warmup_scheduler(app.handle().clone());
            token_keeper::start_token_keeper(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            acp::acp_service,
            extensions::extension_list,
            extensions::extension_import,
            extensions::extension_set_enabled,
            extensions::extension_uninstall,
            extensions::extension_call,
            api_service::api_service_state,
            api_service::api_service_update_settings,
            api_service::api_service_start,
            api_service::api_service_stop,
            api_service::api_service_reset,
            api_service::api_service_check_update,
            api_service::api_service_download_update,
            api_service::api_service_import_runtime,
            api_service::api_service_activate_runtime,
            api_service::api_service_delete_runtime,
            api_service::api_service_cancel_download,
            api_service::api_service_bind_accounts,
            api_service::api_service_list_bound_accounts,
            api_service::api_service_delete_bound_accounts,
            api_service::api_service_delete_account_binding,
            api_service::api_service_sync_codex_instance,
            api_service::api_service_restore_codex_instance,
            service_binding::codex_get_service_oauth_binding,
            service_binding::codex_update_service_oauth_binding,
            app_update::app_update_check,
            app_update::app_update_download,
            app_update::app_update_cancel_download,
            app_update::app_update_open_installer,
            app_update::app_update_install_and_restart,
            app_update::app_update_take_install_error,
            push::push_get_settings,
            push::push_update_settings,
            push::push_run_now,
            push::push_run_rule_now,
            push::push_test_channel,
            push::push_list_logs,
            push::push_count_successful_logs_since,
            push::push_clear_logs,
            list_codex_accounts,
            get_current_codex_account,
            detect_current_codex_account,
            import_codex_from_json,
            import_codex_from_local,
            add_codex_account_with_api_key,
            update_codex_api_key_credentials,
            fetch_codex_api_key_models,
            fetch_codex_api_key_balance,
            check_codex_api_key_model_access,
            set_codex_api_key_default_model,
            update_codex_account_profile,
            complete_codex_hidden_account_cleanup,
            update_codex_account_from_json,
            update_codex_api_key_bound_oauth_account,
            update_codex_account_phone,
            export_codex_accounts,
            export_file::download_codex_export,
            export_file::save_codex_session_pdf,
            codex_oauth_login_start,
            codex_oauth_open_browser,
            codex_oauth_submit_callback_url,
            codex_oauth_login_completed,
            codex_oauth_login_cancel,
            refresh_codex_account_token,
            open_external_url,
            open_path_in_file_manager,
            delete_codex_account,
            instances::get_codex_instance_capabilities,
            instances::list_codex_instances,
            instances::list_session_edit_backups,
            instances::delete_session_edit_backups,
            instances::save_codex_instance,
            delete_codex_instance,
            instances::launch_codex_instance,
            launch_codex_instance_with_services,
            instances::stop_codex_instance,
            instances::restart_codex_instance,
            switch_codex_account,
            sync_api_key_account_to_instance,
            restart_codex_app,
            repair_codex_session_model_compatibility,
            codex_one_click_repair_sessions,
            get_codex_switcher_settings,
            update_codex_switcher_settings,
            get_codex_reset_state,
            initialize_codex_reset_state,
            create_codex_scheduled_reset,
            update_codex_scheduled_reset,
            cancel_codex_scheduled_reset,
            claim_codex_scheduled_reset,
            finish_codex_scheduled_reset,
            append_codex_reset_log,
            delete_codex_reset_log,
            clear_codex_reset_logs,
            read_codex_config_file,
            format_codex_config_file,
            write_codex_config_file,
            reset_codex_config_toml,
            delete_codex_config_toml,
            get_codex_switcher_paths,
            export_codex_switcher_backup,
            start_codex_switcher_backup,
            start_codex_switcher_session_backup,
            list_codex_switcher_backups,
            list_codex_switcher_session_backups,
            restore_codex_switcher_backup,
            restore_codex_switcher_session_backup,
            delete_codex_switcher_backup,
            import_codex_switcher_backup,
            refresh_codex_quota,
            refresh_all_codex_quotas,
            quota_list::check_quota_list_status,
            quota_list::fetch_quota_list,
            consume_codex_reset_credit,
            codex_get_usage_dashboard,
            codex_get_usage_activity,
            codex_list_model_pricing,
            usage::codex_update_model_pricing_batch,
            pricing_sync::codex_get_models_dev_sync_config,
            pricing_sync::codex_update_models_dev_sync_config,
            pricing_sync::codex_record_models_dev_sync_result,
            pricing_sync::codex_fetch_models_dev,
            codex_update_model_pricing,
            codex_delete_model_pricing,
            codex_reset_model_pricing,
            codex_get_pricing_config,
            codex_update_pricing_config,
            codex_list_sessions_across_instances,
            codex_get_session_token_stats_across_instances,
            codex_list_session_content,
            codex_get_session_asset,
            codex_export_session_markdown,
            codex_delete_session_turn,
            codex_delete_session_messages,
            codex_restore_session_turn_backup,
            codex_move_sessions_to_trash_across_instances,
            codex_list_trashed_sessions_across_instances,
            codex_restore_sessions_from_trash_across_instances,
            codex_purge_sessions_from_trash_across_instances,
            codex_copy_session_history_across_instances,
            codex_rename_session_across_instances,
            codex_update_session_working_directory_across_instances,
            codex_repair_session_visibility_across_instances,
            codex_list_session_visibility_repair_instances,
            codex_list_session_visibility_repair_providers,
            opencodex::opencodex_get_system_snapshot,
            opencodex::opencodex_transfer_data,
            opencodex::opencodex_run_action,
            opencodex::opencodex_write_command_input,
            opencodex::opencodex_open_dashboard_window,
            opencodex::opencodex_open_dashboard_browser,
            opencodex::opencodex_read_manager_logs,
            opencodex::opencodex_scan_switcher_accounts,
            opencodex::opencodex_import_switcher_accounts,
            opencodex::opencodex_bind_switcher_accounts,
            opencodex::opencodex_delete_switcher_account,
            opencodex::opencodex_get_engine_update_catalog,
            opencodex::opencodex_install_engine_version,
            opencodex::opencodex_delete_engine_version,
            opencodex::opencodex_get_vision_models,
            opencodex::opencodex_update_vision_models,
            opencodex::opencodex_get_vision_sidecar_settings,
            opencodex::opencodex_update_vision_sidecar_settings,
            opencodex::opencodex_get_image_generation_settings,
            opencodex::opencodex_update_image_generation_settings,
            opencodex::opencodex_get_connection_info,
            opencodex::opencodex_update_connection_info,
            opencodex::opencodex_update_admin_api_enabled,
            opencodex::opencodex_generate_api_key,
            opencodex::opencodex_update_api_key_name,
            opencodex::opencodex_rotate_api_key,
            opencodex::opencodex_delete_api_key,
        ])
        .on_window_event(|window, event| {
            // 只有主窗口销毁才代表应用退出；OpenCodex Web 管理等子窗口关闭时不能停掉 API 服务，
            // 否则 shutting_down 标志会一直置位，后续所有 API 服务操作都会报"应用正在退出"。
            if matches!(event, tauri::WindowEvent::Destroyed) && window.label() == "main" {
                shutdown_background_services(window.app_handle());
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

fn shutdown_background_services(app: &AppHandle) {
    app.state::<acp::AcpState>().stop();
    let process = app.state::<api_service::ApiServiceProcessState>();
    let download = app.state::<api_service::ApiServiceDownloadState>();
    let operation = app.state::<api_service::ApiServiceOperationState>();
    api_service::shutdown_api_service(process, download, operation);
    app_update::shutdown_app_update(app.state::<app_update::AppUpdateDownloadState>());
    push::shutdown_push_scheduler(app.state::<push::PushRuntimeState>());
    extensions::stop_warmup_scheduler();
}

fn start_startup_maintenance(app: AppHandle) {
    thread::spawn(move || {
        // Give the first window paint priority over installer and runtime directory maintenance.
        thread::sleep(Duration::from_secs(2));
        if let Err(error) = app_update::cleanup_pending_update_artifacts_on_startup(&app) {
            eprintln!("App update cleanup failed during startup: {error}");
        }
        if let Err(error) = api_service::prune_api_service_runtimes_on_startup(&app) {
            eprintln!("API service runtime maintenance failed during startup: {error}");
        }
        api_service::start_auto_update_scheduler(app);
    });
}
