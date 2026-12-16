//! Own the loopback chat server. Its stdin is both a private metadata channel
//! and a lifetime signal, including when the desktop process exits abruptly.
use crate::{account::AccountStore, instances, opencodex::OpenCodexBackend};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::Duration,
};
use tauri::{AppHandle, Manager};

pub(super) const DATA_DIR: &str = "acp-chat";

#[derive(Default)]
pub struct AcpState(Mutex<Option<Running>>);

struct Running {
    child: Child,
    address: String,
    bridge: Arc<Mutex<Bridge>>,
}

#[derive(Deserialize)]
struct Ready {
    port: u16,
    token: String,
}

// This allowlist can only be replaced by the desktop picker. The web server
// receives opaque IDs and display data, never a path or an account record.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountChoice {
    id: String,
    label: String,
    plan: String,
    badge_class: String,
    tags: Vec<String>,
    current: bool,
    pinned: bool,
    image_gen_blocked: bool,
    until: Option<i64>,
    remaining: Option<f64>,
    checked: i64,
    available: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
enum InstanceStatus {
    Idle,
    Checking,
    Ready { pid: u32 },
    Failed,
}

#[derive(Serialize)]
pub struct ServiceStatus {
    address: String,
    instance: InstanceStatus,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WorkerMessage {
    Prepare { request: u64, prepare: String },
    Status { instance: InstanceStatus },
}

struct Bridge {
    stdin: Option<ChildStdin>,
    allowed: HashMap<String, String>,
    instance: InstanceStatus,
}

impl Bridge {
    fn send(&mut self, message: &serde_json::Value) -> Result<(), String> {
        let input = self.stdin.as_mut().ok_or("ACP 服务已关闭")?;
        writeln!(input, "{message}").map_err(|_| "无法同步 ACP 账号".into())
    }

    fn sync(&mut self, mut rows: Vec<AccountChoice>, start: bool) -> Result<(), String> {
        self.allowed.clear();
        rows.retain_mut(|row| {
            let key = format!("{:x}", Sha256::digest(row.id.as_bytes()));
            if row.id.is_empty() || self.allowed.contains_key(&key) {
                return false;
            }
            if row.available {
                self.allowed.insert(key.clone(), row.id.clone());
            }
            row.id = key;
            true
        });
        if start {
            self.instance = InstanceStatus::Checking;
        }
        self.send(&serde_json::json!({ "accounts": rows, "start": start }))
    }
}

fn prepare_account(root: &Path, key: &str, id: &str) -> Result<String, String> {
    let instance = instances::acp_instance(root, key)?;
    let store = AccountStore::new_for_instance(
        crate::switcher_account_dir(),
        instance.codex_home,
        &instance.id,
    );
    activate_account(&store, id)
}

fn activate_account(store: &AccountStore, id: &str) -> Result<String, String> {
    let eligible = |a: &crate::account::CodexAccount| {
        a.id == id
            && !a.is_hidden
            && a.auth_mode.as_deref() != Some("apikey")
            && a.openai_api_key
                .as_deref()
                .unwrap_or_default()
                .trim()
                .is_empty()
            && !a.email.trim().is_empty()
    };
    if !store.list_accounts()?.iter().any(eligible) {
        return Err("会话账号不可用".into());
    }
    let account =
        tauri::async_runtime::block_on(crate::token_keeper::ensure_fresh_access_token_for_store(
            store,
            id,
            "ACP 会话账号授权已过期",
        ))?;
    if !eligible(&account) {
        return Err("请重新选择会话账号".into());
    }
    let active = store.switch_account(id)?;
    if !eligible(&active) {
        return Err("会话账号已变更".into());
    }
    Ok(format!(
        "{:x}",
        Sha256::digest(active.email.trim().to_lowercase())
    ))
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Ok(mut bridge) = self.bridge.lock() {
            bridge.allowed.clear();
            bridge.stdin.take();
        }
        for _ in 0..40 {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl AcpState {
    pub fn stop(&self) {
        if let Ok(mut service) = self.0.lock() {
            service.take();
        }
    }
}

fn start(backend: &OpenCodexBackend, port: u16) -> Result<Running, String> {
    launch(
        &backend.bundled_engine_dir()?.join("acp"),
        &backend.bundled_runtime_path()?,
        &crate::switcher_data_dir().join(DATA_DIR),
        &crate::session::codex_cli_path(),
        port,
    )
}

fn launch(
    dir: &Path,
    runtime: &Path,
    root: &Path,
    cli: &Path,
    port: u16,
) -> Result<Running, String> {
    if port != 0 && port < 1024 {
        return Err("请选择 1024 到 65535 之间的端口，或填 0 自动分配".into());
    }
    if !dir.join("dist/index.html").is_file() || !dir.join("dist/adapter.mjs").is_file() {
        return Err("缺少 ACP 会话组件，请运行 npm run build:acp 或重新安装客户端".into());
    }
    let mut command = Command::new(runtime);
    crate::system_command::prepare(&mut command);
    for key in [
        "CODEX_HOME",
        "CODEX_API_KEY",
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "CODEX_CONFIG",
    ] {
        command.env_remove(key);
    }
    let mut child = command
        .current_dir(dir)
        .arg(dir.join("server.ts"))
        .arg(root)
        .arg(port.to_string())
        .arg(cli)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("无法启动 ACP 服务，{err}"))?;
    let stdout = child.stdout.take().ok_or("无法读取 ACP 启动状态")?;
    let bridge = Arc::new(Mutex::new(Bridge {
        stdin: child.stdin.take(),
        allowed: HashMap::new(),
        instance: InstanceStatus::Idle,
    }));
    let mut running = Running {
        child,
        address: String::new(),
        bridge: Arc::clone(&bridge),
    };
    let (tx, rx) = mpsc::channel();
    let root = root.to_path_buf();
    thread::spawn(move || {
        let mut lines = BufReader::new(stdout).lines();
        let Some(Ok(line)) = lines.next() else { return };
        if tx.send(line).is_err() {
            return;
        }
        for line in lines.map_while(Result::ok) {
            let (request, prepare) = match serde_json::from_str(&line) {
                Ok(WorkerMessage::Prepare { request, prepare }) => (request, prepare),
                Ok(WorkerMessage::Status { instance }) => {
                    let Ok(mut b) = bridge.lock() else { break };
                    b.instance = instance;
                    continue;
                }
                Err(_) => continue,
            };
            let id = bridge
                .lock()
                .ok()
                .and_then(|b| b.allowed.get(&prepare).cloned());
            // Do not hold the pipe lock while the account manager is working.
            let identity = id
                .as_deref()
                .and_then(|id| prepare_account(&root, &prepare, id).ok());
            let Ok(mut b) = bridge.lock() else { break };
            let identity = identity.filter(|_| b.allowed.get(&prepare) == id.as_ref());
            if b.send(&serde_json::json!({ "request": request, "identity": identity }))
                .is_err()
            {
                break;
            }
        }
    });
    let line = rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "ACP 服务启动超时")?;
    if line.trim() == "port_busy" {
        return Err("端口已被占用，请换一个端口或填 0 自动分配".into());
    }
    if line.trim() == "missing_cli" {
        return Err("未找到 Codex CLI，请先安装 Codex 客户端或命令行工具".into());
    }
    let ready: Ready =
        serde_json::from_str(&line).map_err(|_| "启动 ACP 失败，请检查本地数据目录和运行时")?;
    if (port != 0 && ready.port != port)
        || ready.port == 0
        || ready.token.len() != 64
        || !ready.token.bytes().all(|v| v.is_ascii_hexdigit())
    {
        return Err("无效的 ACP 服务地址".into());
    }
    running.address = format!("http://127.0.0.1:{}/#{}", ready.port, ready.token);
    Ok(running)
}

#[tauri::command]
pub async fn acp_service(
    app: AppHandle,
    action: String,
    port: Option<u16>,
    accounts: Option<Vec<AccountChoice>>,
) -> Result<Option<ServiceStatus>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AcpState>();
        let mut current = state.0.lock().map_err(|_| "ACP 服务状态不可用")?;
        if let Some(service) = current.as_mut() {
            if service
                .child
                .try_wait()
                .map_err(|e| e.to_string())?
                .is_some()
            {
                current.take();
            }
        }
        let starting = action == "start" && current.is_none();
        match action.as_str() {
            "stop" => {
                current.take();
            }
            "start" if current.is_none() => {
                let backend = app.state::<Arc<OpenCodexBackend>>();
                *current = Some(start(&backend, port.unwrap_or(0))?);
            }
            "open" => {
                crate::external_url::open(&current.as_ref().ok_or("请先开启 ACP 会话")?.address)
                    .map_err(|_| "无法打开系统浏览器，请检查默认浏览器设置")?
            }
            "start" | "status" | "sync" => {}
            _ => return Err("未知的 ACP 操作".into()),
        }
        let Some(service) = current.as_ref() else {
            return Ok(None);
        };
        let mut bridge = service.bridge.lock().map_err(|_| "ACP 账号同步不可用")?;
        if let Some(rows) = accounts {
            bridge.sync(rows, starting)?;
        }
        Ok(Some(ServiceStatus {
            address: service.address.clone(),
            instance: bridge.instance.clone(),
        }))
    })
    .await
    .map_err(|err| err.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_uses_an_isolated_instance_and_rechecks_visibility() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let database = dir.join("account");
        let main = AccountStore::new(database.clone(), dir.join("main"));
        let import = |label: &str| {
            main.import_from_json(
                &serde_json::json!({
                    "email": format!("{label}@example.test"),
                    "access_token_expires_at": "2099-01-01T00:00:00Z",
                    "tokens": { "id_token": label, "access_token": format!("offline-{label}") }
                })
                .to_string(),
            )
            .unwrap()
            .remove(0)
        };
        let primary = import("primary");
        let chat = import("chat");
        main.switch_account(&primary.id).unwrap();
        let key = format!("{:x}", Sha256::digest(chat.id.as_bytes()));
        let home = dir.join("instances").join(&key).join("codex");
        std::fs::create_dir_all(&home).unwrap();
        assert!(instances::acp_instance(dir, "../main").is_err());
        let instance = instances::acp_instance(dir, &key).unwrap();
        assert_eq!(instance.codex_home, home);
        let scoped = AccountStore::new_for_instance(database, instance.codex_home, &instance.id);
        assert_eq!(
            activate_account(&scoped, &chat.id).unwrap(),
            format!("{:x}", Sha256::digest(b"chat@example.test"))
        );
        assert_eq!(main.current_account().unwrap().unwrap().id, primary.id);
        assert_eq!(scoped.current_account().unwrap().unwrap().id, chat.id);
        main.update_account_profile_with_visibility(&chat.id, None, None, Some(true))
            .unwrap();
        assert!(activate_account(&scoped, &chat.id).is_err());
    }

    #[test]
    #[ignore = "requires npm run opencodex:prepare and npm run build:acp"]
    fn loopback_lifecycle_without_login() {
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../opencodex-engine");
        let runtime = engine.join("node_modules/bun/bin/bun.exe");
        let root = tempfile::tempdir().unwrap();
        // No real CLI or account is used in this transport test.
        let start_at = |port| launch(&engine.join("acp"), &runtime, root.path(), &runtime, port);
        let running = start_at(0).unwrap();
        let (base, token) = running.address.split_once('#').unwrap();
        let port = url::Url::parse(base).unwrap().port().unwrap();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let api = format!("{base}api/state");
        assert_eq!(client.get(base).send().unwrap().status(), 200);
        assert_eq!(client.get(&api).send().unwrap().status(), 401);
        let state: serde_json::Value = client
            .get(&api)
            .bearer_auth(token)
            .send()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(state["profiles"], serde_json::json!([]));
        let sync = |rows| running.bridge.lock().unwrap().sync(rows, false).unwrap();
        let wait_for_count = |expected| {
            for _ in 0..80 {
                let data = client
                    .get(&api)
                    .bearer_auth(token)
                    .send()
                    .unwrap()
                    .json::<serde_json::Value>()
                    .unwrap();
                if data["profiles"].as_array().unwrap().len() == expected {
                    return data;
                }
                thread::sleep(Duration::from_millis(15));
            }
            panic!("desktop selection was not synchronized");
        };
        sync(vec![AccountChoice {
            id: "offline-test-account".into(),
            label: "Demo".into(),
            plan: "PLUS".into(),
            badge_class: "plus badge-cyan".into(),
            tags: vec!["Design".into()],
            current: true,
            pinned: true,
            image_gen_blocked: false,
            until: None,
            checked: 0,
            remaining: Some(80.0),
            available: true,
        }]);
        let data = wait_for_count(1);
        assert_eq!(data["profiles"][0]["label"], "Demo");
        assert_eq!(data["profiles"][0]["badgeClass"], "plus badge-cyan");
        assert_eq!(data["profiles"][0]["tags"][0], "Design");
        assert_eq!(data["profiles"][0]["current"], true);
        assert_eq!(data["profiles"][0]["pinned"], true);
        assert_eq!(data["profiles"][0]["imageGenBlocked"], false);
        assert_eq!(data["next"].as_str().unwrap().len(), 64);
        assert!(!data.to_string().contains("offline-test-account"));
        {
            let mut bridge = running.bridge.lock().unwrap();
            bridge.sync(vec![], true).unwrap();
            assert!(matches!(bridge.instance, InstanceStatus::Checking));
        }
        assert_eq!(wait_for_count(0)["next"], "");
        for _ in 0..80 {
            if matches!(
                running.bridge.lock().unwrap().instance,
                InstanceStatus::Idle
            ) {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert!(matches!(
            running.bridge.lock().unwrap().instance,
            InstanceStatus::Idle
        ));
        assert!(start_at(port).err().unwrap().contains("端口已被占用"));
        drop(running);
        assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
    }
}
