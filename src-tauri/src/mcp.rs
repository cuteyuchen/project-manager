//! Local MCP transport. Project reads and mutations stay in the main window's store.
mod http;
#[cfg(test)]
mod tests;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::ErrorKind,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
use tauri::{ipc::Channel, Manager, State, WebviewWindow};
use tempfile::NamedTempFile;
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Options {
    enabled: bool,
    port: u16,
    read: bool,
    write: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Config {
    options: Options,
    key: String,
}

impl Config {
    fn default_disabled() -> Self {
        Self {
            options: Options {
                enabled: false,
                port: 36580,
                read: true,
                write: false,
            },
            key: String::new(),
        }
    }

    fn load(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => {
                let config: Self = serde_json::from_slice(&bytes).map_err(|_| "config")?;
                if config.options.port == 0
                    || URL_SAFE_NO_PAD
                        .decode(&config.key)
                        .map_or(true, |k| k.len() != 32)
                {
                    return Err("config".into());
                }
                Ok(config)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default_disabled()),
            Err(_) => Err("config".into()),
        }
    }

    fn rotate(&mut self) -> Result<(), String> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| "random")?;
        self.key = URL_SAFE_NO_PAD.encode(bytes);
        Ok(())
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let dir = path.parent().ok_or("config")?;
        fs::create_dir_all(dir).map_err(|_| "config")?;
        // NamedTempFile is private on Unix. On Windows this inherits the user's LocalAppData ACL.
        let mut temp = NamedTempFile::new_in(dir).map_err(|_| "config")?;
        serde_json::to_writer(&mut temp, self).map_err(|_| "config")?;
        temp.as_file().sync_all().map_err(|_| "config")?;
        temp.persist(path).map_err(|_| "config")?;
        Ok(())
    }
}

#[derive(Serialize)]
pub(crate) struct Status {
    options: Options,
    running: bool,
}

#[derive(Serialize)]
pub(crate) struct Request {
    sequence: u32,
    body: String,
    read: bool,
    write: bool,
}

#[derive(Deserialize)]
pub(crate) struct Reply {
    status: u16,
    body: Option<Value>,
}

#[derive(Default)]
struct Controller {
    config: Option<Config>,
    channel: Option<Channel<Request>>,
    listener: Option<JoinHandle<()>>,
    sequence: u32,
    pending: Option<(u32, oneshot::Sender<Reply>)>,
}

impl Controller {
    fn status(&self) -> Result<Status, String> {
        Ok(Status {
            options: self.config.as_ref().ok_or("config")?.options,
            running: self
                .listener
                .as_ref()
                .is_some_and(|task| !task.is_finished()),
        })
    }

    fn stop(&mut self) {
        if let Some(task) = self.listener.take() {
            task.abort();
        }
        self.pending = None;
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) fn lock_controller(mutex: &Mutex<Controller>) -> MutexGuard<'_, Controller> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
pub(crate) struct Mcp(Arc<Mutex<Controller>>);

impl Mcp {
    pub(crate) fn stop(&self) {
        lock_controller(&self.0).stop();
    }

    // Called on Tauri's async runtime. Reserve a new socket before committing any changes.
    fn configure(
        &self,
        current: &mut Controller,
        mut next: Config,
        save_to: Option<&Path>,
    ) -> Result<Status, String> {
        let replace = next.options.enabled
            && !current
                .status()
                .is_ok_and(|s| s.running && s.options.port == next.options.port);
        let socket = if replace {
            let socket = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, next.options.port))
                .map_err(|_| "bind")?;
            // Keep the bound port when an internal caller requests an ephemeral listener.
            if next.options.port == 0 {
                next.options.port = socket.local_addr().map_err(|_| "bind")?.port();
            }
            socket.set_nonblocking(true).map_err(|_| "bind")?;
            Some(TcpListener::from_std(socket).map_err(|_| "bind")?)
        } else {
            None
        };
        if let Some(path) = save_to {
            next.save(path)?;
        }
        if replace || !next.options.enabled {
            current.stop();
        }
        current.config = Some(next);
        if let Some(socket) = socket {
            current.listener = Some(tokio::spawn(http::serve(socket, Arc::downgrade(&self.0))));
        }
        current.status()
    }
}

fn main_only(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("window".into());
    }
    Ok(())
}

fn config_path(window: &WebviewWindow) -> Result<PathBuf, String> {
    main_only(window)?;
    let dir = window.path().app_local_data_dir().map_err(|_| "config")?;
    Ok(dir.join("mcp").join("server.json"))
}

#[tauri::command]
pub(crate) async fn mcp_attach(
    window: WebviewWindow,
    state: State<'_, Mcp>,
    channel: Channel<Request>,
) -> Result<Status, String> {
    let path = config_path(&window)?;
    let mut current = lock_controller(&state.inner().0);
    current.channel = Some(channel);
    current.pending = None;
    if current.config.is_none() {
        current.config = Some(Config::load(&path)?);
    }
    let config = current.config.as_ref().unwrap().clone();
    state.configure(&mut current, config, None)
}

#[tauri::command]
pub(crate) fn mcp_status(window: WebviewWindow, state: State<'_, Mcp>) -> Result<Status, String> {
    main_only(&window)?;
    let status = lock_controller(&state.inner().0).status();
    status
}

#[tauri::command]
pub(crate) async fn mcp_apply(
    window: WebviewWindow,
    state: State<'_, Mcp>,
    options: Options,
    rotate: bool,
) -> Result<Status, String> {
    let path = config_path(&window)?;
    if options.port == 0 {
        return Err("port".into());
    }
    let mut current = lock_controller(&state.inner().0);
    let mut next = current.config.clone().ok_or("config")?;
    next.options = options;
    if rotate || next.key.is_empty() {
        next.rotate()?;
    }
    state.configure(&mut current, next, Some(&path))
}

#[tauri::command]
pub(crate) async fn mcp_reset(
    window: WebviewWindow,
    state: State<'_, Mcp>,
) -> Result<Status, String> {
    let path = config_path(&window)?;
    let mut next = Config::default_disabled();
    next.rotate()?;
    let mut current = lock_controller(&state.inner().0);
    state.configure(&mut current, next, Some(&path))
}

#[tauri::command]
pub(crate) fn mcp_client_config(
    window: WebviewWindow,
    state: State<'_, Mcp>,
) -> Result<String, String> {
    main_only(&window)?;
    let current = lock_controller(&state.inner().0);
    if !current.status()?.running {
        return Err("stopped".into());
    }
    let config = current.config.as_ref().ok_or("config")?;
    let client = json!({"mcpServers": {"project-manager": {
        "type": "http",
        "url": format!("http://127.0.0.1:{}/mcp", config.options.port),
        "headers": {"Authorization": format!("Bearer {}", config.key)}
    }}});
    serde_json::to_string_pretty(&client).map_err(|_| "config".into())
}

#[tauri::command]
pub(crate) fn mcp_respond(
    window: WebviewWindow,
    state: State<'_, Mcp>,
    sequence: u32,
    reply: Reply,
) -> Result<(), String> {
    main_only(&window)?;
    let mut current = lock_controller(&state.inner().0);
    if current
        .pending
        .as_ref()
        .is_some_and(|(id, _)| *id == sequence)
    {
        if let Some((_, sender)) = current.pending.take() {
            let _ = sender.send(reply);
        }
    }
    Ok(())
}
