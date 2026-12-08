use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::system_node;

/// 包管理器解析结果
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PmResolveResult {
    pub available: bool,
    pub command_path: Option<String>,
    pub reason: Option<String>,
}

#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(target_os = "windows")]
use std::os::windows::io::AsRawHandle;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
#[cfg(target_os = "windows")]
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;
#[cfg(target_os = "windows")]
const CREATE_NEW_CONSOLE: u32 = 0x00000010;

#[cfg(target_os = "windows")]
struct WindowsJobObject {
    handle: HANDLE,
}

#[cfg(target_os = "windows")]
unsafe impl Send for WindowsJobObject {}
#[cfg(target_os = "windows")]
unsafe impl Sync for WindowsJobObject {}

#[cfg(target_os = "windows")]
impl WindowsJobObject {
    fn new() -> Result<Self, String> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(format!(
                "Failed to create Windows job object: {}",
                std::io::Error::last_os_error()
            ));
        }

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        let result = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };

        if result == 0 {
            unsafe { CloseHandle(handle) };
            return Err(format!(
                "Failed to configure Windows job object: {}",
                std::io::Error::last_os_error()
            ));
        }

        Ok(Self { handle })
    }

    fn assign_child(&self, child: &std::process::Child) -> Result<(), String> {
        let process_handle = child.as_raw_handle() as HANDLE;
        let result = unsafe { AssignProcessToJobObject(self.handle, process_handle) };
        if result == 0 {
            return Err(format!(
                "Failed to assign child process to Windows job object: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsJobObject {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

pub struct RunningProcess {
    pub pid: u32,
    pub session_id: String,
    pub stdin: Option<Arc<Mutex<ChildStdin>>>,
    pub stop_requested: Arc<AtomicBool>,
}

pub struct ProcessState {
    pub processes: Arc<Mutex<HashMap<String, RunningProcess>>>,
    #[cfg(target_os = "windows")]
    job_object: Option<WindowsJobObject>,
}

impl ProcessState {
    pub fn new() -> Self {
        Self {
            processes: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(target_os = "windows")]
            job_object: WindowsJobObject::new().map(Some).unwrap_or_else(|error| {
                eprintln!("{}", error);
                None
            }),
        }
    }
}

struct StreamDecoder {
    pending: Vec<u8>,
}

impl StreamDecoder {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    fn push(&mut self, chunk: &[u8]) -> (Vec<String>, Option<String>) {
        self.pending.extend_from_slice(chunk);
        let mut lines = Vec::new();
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = self.pending.drain(..=pos).collect();
            let text = decode_console_line(&raw);
            lines.push(text.trim_end_matches(['\r', '\n']).to_string());
        }
        let partial = pending_utf8_prefix(&self.pending);
        (lines, partial)
    }

    fn finish(&mut self) -> Option<String> {
        let leftover = std::mem::take(&mut self.pending);
        if leftover.is_empty() {
            return None;
        }
        let text = decode_console_line(&leftover);
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

/// 解码控制台输出。
///
/// Windows 下 cmd 自身的中文报错和 JDK8 / Maven 的输出是 GBK（代码页 936），
/// 直接按 UTF-8 解会变成一片 “�”，用户根本看不出是「命令不存在」还是编译失败。
/// 先按 UTF-8 解，失败再退回 GBK；npm 等输出 UTF-8 的工具不受影响。
fn decode_console_line(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(text) => text.to_string(),
        Err(_) => {
            #[cfg(target_os = "windows")]
            {
                let (decoded, _, _) = encoding_rs::GBK.decode(raw);
                decoded.into_owned()
            }
            #[cfg(not(target_os = "windows"))]
            {
                String::from_utf8_lossy(raw).into_owned()
            }
        }
    }
}

fn pending_utf8_prefix(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let valid = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or(""),
    };
    if valid.is_empty() {
        None
    } else {
        Some(valid.to_string())
    }
}

/// 判断可执行文件是否在 PATH 中（Windows 用 where，Unix 用 which）
fn executable_in_path(name: &str) -> bool {
    #[cfg(target_os = "windows")]
    let status = Command::new("where")
        .arg(name)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    #[cfg(not(target_os = "windows"))]
    let status = Command::new("which")
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    status.map(|code| code.success()).unwrap_or(false)
}

fn java_runtime_available() -> bool {
    if let Ok(home) = std::env::var("JAVA_HOME") {
        let exe = if cfg!(target_os = "windows") {
            "java.exe"
        } else {
            "java"
        };
        if std::path::Path::new(home.trim())
            .join("bin")
            .join(exe)
            .exists()
        {
            return true;
        }
    }
    executable_in_path("java")
}

fn read_pom_tag(content: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = content.find(&open)? + open.len();
    let end = content[start..].find(&close)? + start;
    let value = content[start..end].trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// 从 pom.xml 里读项目声明的 Java 版本，提示时能说清要装 JDK 8 还是 17。
fn required_java_version(project_path: &str) -> Option<String> {
    let pom = std::fs::read_to_string(std::path::Path::new(project_path).join("pom.xml")).ok()?;
    let version = [
        "java.version",
        "maven.compiler.release",
        "maven.compiler.source",
    ]
    .iter()
    .find_map(|tag| read_pom_tag(&pom, tag))?;
    // 1.8 -> 8，17 / 21 原样保留
    Some(
        version
            .strip_prefix("1.")
            .unwrap_or(&version)
            .trim()
            .to_string(),
    )
}

/// 运行 Java 构建命令前先确认 JDK / 构建工具是否可用。
///
/// 等到 cmd 里才报“'mvn' 不是内部或外部命令”，用户只能看到一串乱码，
/// 既不知道缺什么，也不知道该装什么。这里在启动前给出可操作的提示。
fn preflight_build_command(command: &str, project_path: &str) -> Result<(), String> {
    let program = command.trim().split_whitespace().next().unwrap_or("");
    let program = program
        .trim_matches(|c| c == '"' || c == '\'')
        .to_ascii_lowercase();

    let (tool, wrapper_file) = match program.as_str() {
        "mvn" | "mvn.cmd" => ("Maven", None),
        "mvnw" | "mvnw.cmd" | "./mvnw" => (
            "Maven",
            Some(if cfg!(target_os = "windows") {
                "mvnw.cmd"
            } else {
                "mvnw"
            }),
        ),
        "gradle" | "gradle.bat" => ("Gradle", None),
        "gradlew" | "gradlew.bat" | "./gradlew" => (
            "Gradle",
            Some(if cfg!(target_os = "windows") {
                "gradlew.bat"
            } else {
                "gradlew"
            }),
        ),
        // 不是 Java 构建命令就不插手，npm / 自定义脚本保持原样
        _ => return Ok(()),
    };

    let mut missing: Vec<String> = Vec::new();

    if !java_runtime_available() {
        let jdk = match required_java_version(project_path) {
            Some(version) => format!("JDK {version}（配置 JAVA_HOME）"),
            None => "JDK（配置 JAVA_HOME）".to_string(),
        };
        missing.push(jdk);
    }

    match wrapper_file {
        Some(file) => {
            if !std::path::Path::new(project_path).join(file).exists() {
                missing.push(format!("{file}（项目根目录未找到）"));
            }
        }
        None => {
            if !executable_in_path(if tool == "Maven" { "mvn" } else { "gradle" }) {
                missing.push(format!("{tool}（加入 PATH）"));
            }
        }
    }

    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "缺少 {}：请安装并配置后重启应用再试。",
            missing.join("、")
        ))
    }
}

/// pnpm 只有在 node_modules 里的 `.modules.yaml` 与当前 store / 虚拟 store 不一致时，
/// 才会要求「清空 node_modules 重装」。这个确认依赖 TTY：Runner 的 stdin 是管道，
/// pnpm 会直接以 ERR_PNPM_ABORTED_REMOVE_MODULES_DIR_NO_TTY 退出，安装命令必然失败。
/// pnpm 10 不读取 npm_config_* 环境变量中的这一项（实测无效），只能用 CLI 开关关掉确认，
/// 让 pnpm 按终端里的默认答案继续（清空后重装），而不是直接中止。
fn with_noninteractive_install_flag(command: &str) -> Option<String> {
    if !is_pnpm_install_command(command) {
        return None;
    }
    Some(format!(
        "{} --config.confirm-modules-purge=false",
        command.trim_end()
    ))
}

/// 仅对「单独一条 pnpm install / i / add」生效：组合命令里追加参数会插到错误位置。
fn is_pnpm_install_command(command: &str) -> bool {
    if command.contains(|c| matches!(c, '&' | '|' | ';' | '>' | '<')) {
        return false;
    }
    let tokens: Vec<&str> = command.split_whitespace().collect();
    let Some(index) = tokens.iter().position(|token| is_pnpm_token(token)) else {
        return false;
    };
    tokens[index + 1..]
        .iter()
        .find(|token| !token.starts_with('-'))
        .map(|token| token.trim_matches('"'))
        .is_some_and(|sub| matches!(sub, "install" | "i" | "add"))
}

/// 兼容裸命令、`.cmd` shim、corepack 的 pnpm.js 以及 nvm 目录下的 pnpm.cjs。
fn is_pnpm_token(token: &str) -> bool {
    let path = token.trim_matches(|c| c == '"' || c == '\'');
    let name = path
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "pnpm" | "pnpm.cmd" | "pnpm.exe" | "pnpm.js" | "pnpm.cjs"
    )
}

fn spawn_output_reader<R: Read + Send + 'static>(
    app: AppHandle,
    command_key: String,
    session_id: String,
    stream_type: &'static str,
    reader: R,
    log_manager: Arc<Mutex<LogManager>>,
    log_prefix: Option<&'static str>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut decoder = StreamDecoder::new();
        let mut last_partial = String::new();
        let mut last_partial_emit = Instant::now() - Duration::from_secs(1);
        let mut chunk = [0u8; 4096];
        loop {
            let n = match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            let (lines, partial) = decoder.push(&chunk[..n]);
            for line in lines {
                last_partial.clear();
                let payload = line.clone();
                let _ = app.emit(
                    "project-output",
                    serde_json::json!({
                        "id": command_key.clone(),
                        "commandKey": command_key.clone(),
                        "sessionId": session_id.clone(),
                        "stream": stream_type,
                        "type": stream_type,
                        "data": payload,
                        "partial": false
                    }),
                );
                if let Ok(mut manager) = log_manager.lock() {
                    let stored = match log_prefix {
                        Some(prefix) => format!("{prefix}{line}"),
                        None => line,
                    };
                    manager.append(stored);
                }
            }
            if let Some(partial) = partial {
                let now = Instant::now();
                if partial != last_partial
                    || now.duration_since(last_partial_emit) >= Duration::from_millis(80)
                {
                    last_partial = partial.clone();
                    last_partial_emit = now;
                    let _ = app.emit(
                        "project-output",
                        serde_json::json!({
                            "id": command_key.clone(),
                            "commandKey": command_key.clone(),
                            "sessionId": session_id.clone(),
                            "stream": stream_type,
                            "type": stream_type,
                            "data": partial,
                            "partial": true
                        }),
                    );
                }
            }
        }
        if let Some(partial) = decoder.finish() {
            let _ = app.emit(
                "project-output",
                serde_json::json!({
                    "id": command_key.clone(),
                    "commandKey": command_key.clone(),
                    "sessionId": session_id.clone(),
                    "stream": stream_type,
                    "type": stream_type,
                    "data": partial,
                    "partial": false
                }),
            );
            if let Ok(mut manager) = log_manager.lock() {
                let stored = match log_prefix {
                    Some(prefix) => format!("{prefix}{partial}"),
                    None => partial.clone(),
                };
                manager.append(stored);
            }
        }
    })
}

#[cfg(unix)]
fn spawn_parent_watchdog(child_pid: u32) {
    let parent_pid = std::process::id();
    let script = format!(
        "parent={parent_pid}; target={child_pid}; \
         while kill -0 \"$parent\" 2>/dev/null; do sleep 1; done; \
         kill -TERM -- -$target 2>/dev/null || kill -TERM $target 2>/dev/null; \
         sleep 2; \
         kill -KILL -- -$target 2>/dev/null || kill -KILL $target 2>/dev/null"
    );

    let _ = Command::new("sh")
        .arg("-c")
        .arg(script)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn();
}

#[cfg(target_os = "windows")]
fn terminate_process_tree(pid: u32) -> Result<(), String> {
    let status = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F", "/T"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("taskkill failed with status {status}"))
    }
}

#[cfg(unix)]
fn terminate_process_tree(pid: u32) -> Result<(), String> {
    let script = format!(
        "target={pid}; \
         kill -TERM -- -$target 2>/dev/null || kill -TERM $target 2>/dev/null; \
         sleep 2; \
         kill -KILL -- -$target 2>/dev/null || kill -KILL $target 2>/dev/null"
    );

    Command::new("sh")
        .arg("-c")
        .arg(script)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

pub fn cleanup_processes(state: &ProcessState) {
    let processes = state.processes.clone();
    // Use unwrap_or_else to handle poisoned mutex gracefully, though panic on exit is also acceptable
    // Assign lock result to a variable to ensure correct drop order and avoid "borrowed value does not live long enough" error
    let lock_result = processes.lock();
    if let Ok(mut lock) = lock_result {
        for (id, process) in lock.iter() {
            println!("Killing process {} (PID: {})", id, process.pid);
            #[cfg(target_os = "windows")]
            {
                let _ = Command::new("taskkill")
                    .args(&["/PID", &process.pid.to_string(), "/F", "/T"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = terminate_process_tree(process.pid);
            }
        }
        lock.clear();
    }
}

// Log Manager to handle 500 lines limit
struct LogManager {
    file: File,
    buffer: VecDeque<String>,
    lines_since_rewrite: usize,
}

impl LogManager {
    fn new(path: &std::path::Path) -> Result<Self, String> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(path)
            .map_err(|e| e.to_string())?;

        Ok(Self {
            file,
            buffer: VecDeque::with_capacity(500),
            lines_since_rewrite: 0,
        })
    }

    fn append(&mut self, line: String) {
        // Add to memory buffer
        if self.buffer.len() >= 500 {
            self.buffer.pop_front();
        }
        self.buffer.push_back(line.clone());

        // Append to file
        if let Err(e) = writeln!(self.file, "{}", line) {
            eprintln!("Failed to write to log file: {}", e);
        }

        self.lines_since_rewrite += 1;

        // Periodic rewrite to keep file size in check (every 500 new lines)
        if self.lines_since_rewrite >= 500 {
            self.rewrite_file();
            self.lines_since_rewrite = 0;
        }
    }

    fn rewrite_file(&mut self) {
        if let Err(e) = self.file.set_len(0) {
            eprintln!("Failed to truncate log file: {}", e);
            return;
        }
        if let Err(e) = self.file.seek(SeekFrom::Start(0)) {
            eprintln!("Failed to seek log file: {}", e);
            return;
        }

        for line in &self.buffer {
            if let Err(e) = writeln!(self.file, "{}", line) {
                eprintln!("Failed to write to log file during rewrite: {}", e);
            }
        }

        // Ensure we are back at the end for future appends (though writeln moves cursor, explicit seek is safer if mixed)
        // Actually writeln moves the cursor. set_len(0) + seek(0) + writeln... leaves cursor at end.
    }
}

#[tauri::command]
pub fn run_project_command(
    app: AppHandle,
    state: State<'_, ProcessState>,
    command_key: String,
    session_id: String,
    path: String,
    script: String,
    package_manager: String,
    node_path: String,
    command_path: Option<String>,
    pm_node_path: Option<String>,
) -> Result<(), String> {
    let processes = state.processes.clone();
    let mut processes_lock = processes.lock().map_err(|e| e.to_string())?;

    if processes_lock.contains_key(&command_key) {
        return Err("Project is already running".to_string());
    }

    // Setup Log File
    // Use logs directory relative to executable
    let base_log_dir = if let Ok(exe_path) = std::env::current_exe() {
        if let Some(parent) = exe_path.parent() {
            parent.join("logs")
        } else {
            app.path()
                .app_log_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("logs"))
        }
    } else {
        app.path()
            .app_log_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("logs"))
    };

    // Determine Project Name
    let project_path_buf = std::path::Path::new(&path);
    let mut project_name = project_path_buf
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown_project".to_string());

    // Try to read package.json for a better name
    let pkg_path = project_path_buf.join("package.json");
    if pkg_path.exists() {
        if let Ok(content) = fs::read_to_string(&pkg_path) {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(name) = json.get("name").and_then(|v| v.as_str()) {
                    project_name = name.to_string();
                }
            }
        }
    }

    // Sanitize Project Name for directory
    let safe_project_name = project_name.replace(
        |c: char| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'),
        "_",
    );

    let project_log_dir = base_log_dir.join(&safe_project_name);

    if !project_log_dir.exists() {
        fs::create_dir_all(&project_log_dir).map_err(|e| e.to_string())?;
    }

    // Sanitize script name for filename
    let safe_script = script.replace(
        |c: char| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'),
        "_",
    );

    let log_file_path = project_log_dir.join(format!("{}.log", safe_script));

    let log_manager = Arc::new(Mutex::new(LogManager::new(&log_file_path)?));

    // Construct full command and environment
    let full_cmd_str: String;
    let mut command_builder: Command;

    #[cfg(target_os = "windows")]
    {
        let current_path = std::env::var("PATH").unwrap_or_default();

        // Handle if node_path is a file (e.g. node.exe) instead of directory
        let mut node_dir_str = node_path.clone();
        if !node_path.is_empty() {
            let p = std::path::Path::new(&node_path);
            if p.is_file() {
                if let Some(parent) = p.parent() {
                    node_dir_str = parent.to_string_lossy().to_string();
                }
            }
        }

        // Ensure node.exe exists (nvm-windows compat for node64.exe)
        if !node_dir_str.is_empty() {
            ensure_node_exe_in_dir(std::path::Path::new(&node_dir_str));
        }

        // 构建 PATH：项目 Node 目录优先，其次 PM 所在 Node 目录（source='default' 时）
        let mut new_path = if !node_dir_str.is_empty() {
            format!("{};{}", node_dir_str, current_path)
        } else {
            current_path.clone()
        };

        // 如果 PM 来自不同的 Node 目录（default source），将其也加入 PATH
        if let Some(ref pm_np) = pm_node_path {
            if !pm_np.is_empty() && pm_np != &node_dir_str {
                new_path = if !node_dir_str.is_empty() {
                    format!("{};{};{}", node_dir_str, pm_np, current_path)
                } else {
                    format!("{};{}", pm_np, current_path)
                };
            }
        }

        // 包管理器路径由前端解析结果明确传入；后端只检查当前 Node 目录，不扫描其它 NVM 版本兜底。
        let node_executable = if !node_dir_str.is_empty() {
            let p = std::path::Path::new(&node_dir_str).join("node.exe");
            format!("\"{}\"", p.to_string_lossy())
        } else {
            "node".to_string()
        };

        let pm_cmd = if let Some(ref cp) = command_path {
            if !cp.is_empty() {
                if package_manager == "npm" && cp.to_ascii_lowercase().ends_with("npm-cli.js") {
                    format!("{} \"{}\"", node_executable, cp)
                } else {
                    cp.clone()
                }
            } else if !node_dir_str.is_empty() {
                let node_dir = std::path::Path::new(&node_dir_str);
                let node_exe_path = node_dir.join("node.exe");
                let npm_cli_js = node_dir
                    .join("node_modules")
                    .join("npm")
                    .join("bin")
                    .join("npm-cli.js");
                if npm_cli_js.exists() {
                    format!(
                        "\"{}\" \"{}\"",
                        node_exe_path.to_string_lossy(),
                        npm_cli_js.to_string_lossy()
                    )
                } else {
                    let pm_path_cmd = node_dir.join(format!("{}.cmd", package_manager));
                    if pm_path_cmd.exists() {
                        format!("\"{}\"", pm_path_cmd.to_string_lossy())
                    } else {
                        package_manager.clone()
                    }
                }
            } else {
                if package_manager == "npm"
                    || package_manager == "pnpm"
                    || package_manager == "yarn"
                {
                    format!("{}.cmd", package_manager)
                } else {
                    package_manager.clone()
                }
            }
        } else if !node_dir_str.is_empty() {
            let node_dir = std::path::Path::new(&node_dir_str);
            let node_exe_path = node_dir.join("node.exe");
            let npm_cli_js = node_dir
                .join("node_modules")
                .join("npm")
                .join("bin")
                .join("npm-cli.js");
            if npm_cli_js.exists() {
                format!(
                    "\"{}\" \"{}\"",
                    node_exe_path.to_string_lossy(),
                    npm_cli_js.to_string_lossy()
                )
            } else {
                let pm_path_cmd = node_dir.join(format!("{}.cmd", package_manager));
                if pm_path_cmd.exists() {
                    format!("\"{}\"", pm_path_cmd.to_string_lossy())
                } else {
                    package_manager.clone()
                }
            }
        } else {
            if package_manager == "npm" || package_manager == "pnpm" || package_manager == "yarn" {
                format!("{}.cmd", package_manager)
            } else {
                package_manager.clone()
            }
        };

        // Quote the script name to handle special characters (e.g. "build:prod")
        full_cmd_str = format!("{} -v && {} run \"{}\"", node_executable, pm_cmd, script);

        command_builder = Command::new("cmd");
        command_builder
            .raw_arg(format!(" /C \"{}\"", full_cmd_str))
            .env("PATH", new_path)
            .env_remove("SASS_BINARY_PATH")
            .creation_flags(CREATE_NO_WINDOW);
    }

    #[cfg(not(target_os = "windows"))]
    {
        let current_path = std::env::var("PATH").unwrap_or_default();

        let mut node_dir_str = node_path.clone();
        if !node_path.is_empty() {
            let p = std::path::Path::new(&node_path);
            // On Unix, nodePath is usually .../bin/node
            if p.is_file() {
                if let Some(parent) = p.parent() {
                    node_dir_str = parent.to_string_lossy().to_string();
                }
            } else if !p.exists() {
                // Maybe it is a dir but checks failed? Or user provided bad path.
                // We keep it as is or try to append bin?
                // Let's assume user might provide version root instead of bin
                // But for now let's stick to simple file check
            }
        }

        // 构建 PATH：项目 Node 目录优先，其次 PM 所在 Node 目录（source='default' 时）
        let mut new_path = if !node_dir_str.is_empty() {
            format!("{}:{}", node_dir_str, current_path)
        } else {
            current_path.clone()
        };

        // 如果 PM 来自不同的 Node 目录（default source），将其也加入 PATH
        if let Some(ref pm_np) = pm_node_path {
            if !pm_np.is_empty() && pm_np != &node_dir_str {
                new_path = if !node_dir_str.is_empty() {
                    format!("{}:{}:{}", node_dir_str, pm_np, current_path)
                } else {
                    format!("{}:{}", pm_np, current_path)
                };
            }
        }

        // If command_path is explicitly provided (from frontend PM resolution), use it directly
        let node_executable = if !node_dir_str.is_empty() {
            let p = std::path::Path::new(&node_dir_str).join("node");
            format!("\"{}\"", p.to_string_lossy())
        } else {
            "node".to_string()
        };

        let pm_cmd = if let Some(ref cp) = command_path {
            if !cp.is_empty() {
                if package_manager == "npm" && cp.ends_with("npm-cli.js") {
                    format!("{} \"{}\"", node_executable, cp)
                } else {
                    cp.clone()
                }
            } else if !node_dir_str.is_empty() {
                let node_dir = std::path::Path::new(&node_dir_str);
                let npm_cli_js_bin = node_dir
                    .join("node_modules")
                    .join("npm")
                    .join("bin")
                    .join("npm-cli.js");
                let npm_cli_js_lib = node_dir
                    .parent()
                    .map(|p| {
                        p.join("lib")
                            .join("node_modules")
                            .join("npm")
                            .join("bin")
                            .join("npm-cli.js")
                    })
                    .unwrap_or_else(|| std::path::PathBuf::from(""));
                if npm_cli_js_bin.exists() {
                    format!(
                        "\"{}\" \"{}\"",
                        node_dir.join("node").to_string_lossy(),
                        npm_cli_js_bin.to_string_lossy()
                    )
                } else if npm_cli_js_lib.exists() {
                    format!(
                        "\"{}\" \"{}\"",
                        node_dir.join("node").to_string_lossy(),
                        npm_cli_js_lib.to_string_lossy()
                    )
                } else {
                    package_manager.clone()
                }
            } else {
                package_manager.clone()
            }
        } else if !node_dir_str.is_empty() {
            let node_dir = std::path::Path::new(&node_dir_str);
            let npm_cli_js_bin = node_dir
                .join("node_modules")
                .join("npm")
                .join("bin")
                .join("npm-cli.js");
            let npm_cli_js_lib = node_dir
                .parent()
                .map(|p| {
                    p.join("lib")
                        .join("node_modules")
                        .join("npm")
                        .join("bin")
                        .join("npm-cli.js")
                })
                .unwrap_or_else(|| std::path::PathBuf::from(""));
            if npm_cli_js_bin.exists() {
                format!(
                    "\"{}\" \"{}\"",
                    node_dir.join("node").to_string_lossy(),
                    npm_cli_js_bin.to_string_lossy()
                )
            } else if npm_cli_js_lib.exists() {
                format!(
                    "\"{}\" \"{}\"",
                    node_dir.join("node").to_string_lossy(),
                    npm_cli_js_lib.to_string_lossy()
                )
            } else {
                package_manager.clone()
            }
        } else {
            package_manager.clone()
        };

        full_cmd_str = format!("{} -v && {} run \"{}\"", node_executable, pm_cmd, script);

        command_builder = Command::new("sh");
        command_builder
            .arg("-c")
            .arg(&full_cmd_str)
            .env("PATH", new_path);
    }

    // Common Env Vars
    // Check if Node version < 17 (legacy provider check)
    let use_legacy_provider = !node_path.contains("v14.")
        && !node_path.contains("v16.")
        && !node_path.contains("v12.")
        && !node_path.contains("v10.");

    if use_legacy_provider {
        command_builder.env("NODE_OPTIONS", "--openssl-legacy-provider");
    } else {
        command_builder.env_remove("NODE_OPTIONS");
    }

    command_builder
        .current_dir(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    command_builder.process_group(0);

    // Emit initial log
    let _ = app.emit(
        "project-output",
        serde_json::json!({
            "id": command_key.clone(),
            "commandKey": command_key.clone(),
            "sessionId": session_id.clone(),
            "stream": "stdout",
            "type": "stdout",
            "data": format!("Executing: {}", full_cmd_str),
            "partial": false
        }),
    );

    if let Ok(mut manager) = log_manager.lock() {
        manager.append(format!("Executing: {}", full_cmd_str));
    }

    let mut child = command_builder.spawn().map_err(|e| e.to_string())?;

    #[cfg(target_os = "windows")]
    if let Some(job_object) = &state.job_object {
        if let Err(error) = job_object.assign_child(&child) {
            eprintln!("{}", error);
        }
    }

    let pid = child.id();
    let started_at = Instant::now();

    #[cfg(unix)]
    spawn_parent_watchdog(pid);

    let stdin = child.stdin.take().map(|stdin| Arc::new(Mutex::new(stdin)));
    let stop_requested = Arc::new(AtomicBool::new(false));
    processes_lock.insert(
        command_key.clone(),
        RunningProcess {
            pid,
            session_id: session_id.clone(),
            stdin,
            stop_requested: stop_requested.clone(),
        },
    );
    drop(processes_lock);

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let stdout_reader = spawn_output_reader(
        app.clone(),
        command_key.clone(),
        session_id.clone(),
        "stdout",
        stdout,
        log_manager.clone(),
        None,
    );
    let stderr_reader = spawn_output_reader(
        app.clone(),
        command_key.clone(),
        session_id.clone(),
        "stderr",
        stderr,
        log_manager.clone(),
        Some("ERR: "),
    );

    let command_key_clone = command_key.clone();
    let session_id_clone = session_id.clone();
    let app_clone3 = app.clone();
    let processes_clone = state.processes.clone();
    let log_manager3 = log_manager.clone();
    thread::spawn(move || {
        let wait_result = child.wait();
        let (exit_code, wait_error) = match wait_result {
            Ok(status) => (status.code(), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let duration_ms = started_at.elapsed().as_millis() as u64;

        // child.wait() may complete before the last stdout/stderr reader flushes.
        // The exit event is emitted only after both reader threads have joined.
        let _ = stdout_reader
            .join()
            .map_err(|_| eprintln!("stdout reader panicked for {}", command_key_clone));
        let _ = stderr_reader
            .join()
            .map_err(|_| eprintln!("stderr reader panicked for {}", command_key_clone));

        let stopped = stop_requested.load(Ordering::SeqCst);
        if let Ok(mut lock) = processes_clone.lock() {
            if lock
                .get(&command_key_clone)
                .is_some_and(|process| process.session_id == session_id_clone)
            {
                lock.remove(&command_key_clone);
            }
        }

        if let Ok(mut manager) = log_manager3.lock() {
            manager.rewrite_file();
        }

        let _ = app_clone3.emit(
            "project-exit",
            serde_json::json!({
                "id": command_key_clone.clone(),
                "commandKey": command_key_clone,
                "sessionId": session_id_clone,
                "exitCode": exit_code,
                "stopped": stopped,
                "durationMs": duration_ms,
                "waitError": wait_error,
            }),
        );
    });

    Ok(())
}

#[tauri::command]
pub fn stop_project_command(
    state: State<'_, ProcessState>,
    command_key: String,
) -> Result<(), String> {
    let processes = state.processes.clone();
    let (pid, stop_requested) = {
        let lock = processes.lock().map_err(|e| e.to_string())?;
        let process = lock
            .get(&command_key)
            .ok_or_else(|| format!("commandKey 不存在: {command_key}"))?;
        (process.pid, process.stop_requested.clone())
    };

    stop_requested.store(true, Ordering::SeqCst);
    if let Err(error) = terminate_process_tree(pid) {
        stop_requested.store(false, Ordering::SeqCst);
        return Err(error);
    }
    Ok(())
}

#[tauri::command]
pub fn send_project_input(
    state: State<'_, ProcessState>,
    command_key: String,
    input: String,
) -> Result<(), String> {
    let processes = state.processes.lock().map_err(|e| e.to_string())?;
    let Some(process) = processes.get(&command_key) else {
        return Err("commandKey 不存在".to_string());
    };
    let Some(stdin) = process.stdin.clone() else {
        return Err("stdin closed".to_string());
    };
    drop(processes);
    let mut stdin = stdin.lock().map_err(|e| e.to_string())?;
    stdin.write_all(input.as_bytes()).map_err(|e| {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            "broken pipe".to_string()
        } else {
            e.to_string()
        }
    })?;
    stdin.flush().map_err(|e| {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            "broken pipe".to_string()
        } else {
            e.to_string()
        }
    })
}

#[tauri::command]
pub fn close_project_input(
    state: State<'_, ProcessState>,
    command_key: String,
) -> Result<(), String> {
    let mut processes = state.processes.lock().map_err(|e| e.to_string())?;
    let Some(process) = processes.get_mut(&command_key) else {
        return Err("commandKey 不存在".to_string());
    };
    process.stdin = None;
    Ok(())
}

#[tauri::command]
pub fn run_custom_command(
    app: AppHandle,
    state: State<'_, ProcessState>,
    command_key: String,
    session_id: String,
    path: String,
    command: String,
    node_path: Option<String>,
    pm_node_path: Option<String>,
) -> Result<(), String> {
    let processes = state.processes.clone();
    let mut processes_lock = processes.lock().map_err(|e| e.to_string())?;

    if processes_lock.contains_key(&command_key) {
        return Err("Command is already running".to_string());
    }

    // Java 构建命令先做环境预检，缺 JDK / Maven 时给出可读提示，
    // 不要把 cmd 的“不是内部或外部命令”抛给用户
    preflight_build_command(&command, &path)?;

    // 见 with_noninteractive_install_flag：pnpm 在无终端时遇到需要重建 node_modules 会直接中止
    let (command, install_flag_appended) = match with_noninteractive_install_flag(&command) {
        Some(adjusted) => (adjusted, true),
        None => (command, false),
    };

    // Setup Log File
    let base_log_dir = if let Ok(exe_path) = std::env::current_exe() {
        if let Some(parent) = exe_path.parent() {
            parent.join("logs")
        } else {
            app.path()
                .app_log_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("logs"))
        }
    } else {
        app.path()
            .app_log_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("logs"))
    };

    let project_path_buf = std::path::Path::new(&path);
    let project_name = project_path_buf
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown_project".to_string());

    let safe_project_name = project_name.replace(
        |c: char| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'),
        "_",
    );

    let project_log_dir = base_log_dir.join(&safe_project_name);
    if !project_log_dir.exists() {
        fs::create_dir_all(&project_log_dir).map_err(|e| e.to_string())?;
    }

    // Use a hash of the command as filename to avoid path issues
    let safe_cmd = command.replace(
        |c: char| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'),
        "_",
    );
    let log_file_path = project_log_dir.join(format!(
        "custom_{}.log",
        &safe_cmd[..safe_cmd.len().min(50)]
    ));

    let log_manager = Arc::new(Mutex::new(LogManager::new(&log_file_path)?));

    let mut command_builder: Command;

    #[cfg(target_os = "windows")]
    {
        command_builder = Command::new("cmd");
        command_builder
            .raw_arg(format!(" /C \"{}\"", command))
            .creation_flags(CREATE_NO_WINDOW);
    }

    #[cfg(not(target_os = "windows"))]
    {
        command_builder = Command::new("sh");
        command_builder.arg("-c").arg(&command);
    }

    // 自定义命令不能直接继承启动应用时的旧 NVM PATH。
    if let Some(path_env) = build_command_path_env(
        node_path.as_deref().unwrap_or_default(),
        pm_node_path.as_deref(),
        &system_node::latest_effective_path(),
    ) {
        command_builder.env("PATH", path_env);
    }

    command_builder
        .current_dir(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    command_builder.process_group(0);

    // Emit initial log
    let _ = app.emit(
        "project-output",
        serde_json::json!({
            "id": command_key.clone(),
            "commandKey": command_key.clone(),
            "sessionId": session_id.clone(),
            "stream": "stdout",
            "type": "stdout",
            "data": format!("Executing: {}", command),
            "partial": false
        }),
    );

    if let Ok(mut manager) = log_manager.lock() {
        manager.append(format!("Executing: {}", command));
    }

    // 让用户知道 node_modules 可能被清空重建，避免安装时目录"突然消失"的困惑
    if install_flag_appended {
        let notice = "已关闭 pnpm 的 node_modules 重建确认：无终端环境下 pnpm 会直接中止，这里改为自动清空重装";
        let _ = app.emit(
            "project-output",
            serde_json::json!({
                "id": command_key.clone(),
                "commandKey": command_key.clone(),
                "sessionId": session_id.clone(),
                "stream": "stdout",
                "type": "stdout",
                "data": format!("[Runner] {}", notice),
                "partial": false
            }),
        );
        if let Ok(mut manager) = log_manager.lock() {
            manager.append(format!("[Runner] {}", notice));
        }
    }

    let mut child = command_builder.spawn().map_err(|e| e.to_string())?;

    #[cfg(target_os = "windows")]
    if let Some(job_object) = &state.job_object {
        if let Err(error) = job_object.assign_child(&child) {
            eprintln!("{}", error);
        }
    }

    let pid = child.id();
    let started_at = Instant::now();

    #[cfg(unix)]
    spawn_parent_watchdog(pid);

    let stdin = child.stdin.take().map(|stdin| Arc::new(Mutex::new(stdin)));
    let stop_requested = Arc::new(AtomicBool::new(false));
    processes_lock.insert(
        command_key.clone(),
        RunningProcess {
            pid,
            session_id: session_id.clone(),
            stdin,
            stop_requested: stop_requested.clone(),
        },
    );
    drop(processes_lock);

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let stdout_reader = spawn_output_reader(
        app.clone(),
        command_key.clone(),
        session_id.clone(),
        "stdout",
        stdout,
        log_manager.clone(),
        None,
    );
    let stderr_reader = spawn_output_reader(
        app.clone(),
        command_key.clone(),
        session_id.clone(),
        "stderr",
        stderr,
        log_manager.clone(),
        Some("ERR: "),
    );

    let command_key_clone = command_key.clone();
    let session_id_clone = session_id.clone();
    let app_clone3 = app.clone();
    let processes_clone = state.processes.clone();
    let log_manager3 = log_manager.clone();
    thread::spawn(move || {
        let wait_result = child.wait();
        let (exit_code, wait_error) = match wait_result {
            Ok(status) => (status.code(), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let duration_ms = started_at.elapsed().as_millis() as u64;

        // The close/exit event must be the last lifecycle event for this session.
        let _ = stdout_reader
            .join()
            .map_err(|_| eprintln!("stdout reader panicked for {}", command_key_clone));
        let _ = stderr_reader
            .join()
            .map_err(|_| eprintln!("stderr reader panicked for {}", command_key_clone));

        let stopped = stop_requested.load(Ordering::SeqCst);
        if let Ok(mut lock) = processes_clone.lock() {
            if lock
                .get(&command_key_clone)
                .is_some_and(|process| process.session_id == session_id_clone)
            {
                lock.remove(&command_key_clone);
            }
        }

        if let Ok(mut manager) = log_manager3.lock() {
            manager.rewrite_file();
        }

        let _ = app_clone3.emit(
            "project-exit",
            serde_json::json!({
                "id": command_key_clone.clone(),
                "commandKey": command_key_clone,
                "sessionId": session_id_clone,
                "exitCode": exit_code,
                "stopped": stopped,
                "durationMs": duration_ms,
                "waitError": wait_error,
            }),
        );
    });

    Ok(())
}

#[tauri::command]
pub fn open_in_editor(path: String, editor: String) -> Result<(), String> {
    let editor = editor.trim().trim_matches('"');
    let editor_cmd = if editor.is_empty() { "code" } else { editor };

    #[cfg(target_os = "windows")]
    Command::new("cmd")
        .args(&["/C", "start", "", editor_cmd, &path])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;

    #[cfg(target_os = "macos")]
    Command::new("open")
        .args(&["-a", editor_cmd, &path])
        .spawn()
        .map_err(|e| e.to_string())?;

    #[cfg(target_os = "linux")]
    Command::new(editor_cmd)
        .arg(&path)
        .spawn()
        .map_err(|e| e.to_string())?;

    Ok(())
}

#[cfg(target_os = "windows")]
fn get_git_bash_path() -> Option<String> {
    let program_files = std::env::var("ProgramFiles").unwrap_or_default();
    let program_files_x86 = std::env::var("ProgramFiles(x86)").unwrap_or_default();
    let local_app_data = std::env::var("LOCALAPPDATA").unwrap_or_default();

    let paths = vec![
        format!("{}\\Git\\git-bash.exe", program_files),
        format!("{}\\Git\\git-bash.exe", program_files_x86),
        format!("{}\\Programs\\Git\\git-bash.exe", local_app_data),
    ];

    for path in paths {
        if std::path::Path::new(&path).exists() {
            return Some(path);
        }
    }
    None
}

/// On Windows, nvm-windows may store the executable as `node64.exe` (or `node32.exe`)
/// instead of `node.exe` for older Node versions. This function ensures a `node.exe`
/// exists in the given directory by creating a hard link when necessary.
#[cfg(target_os = "windows")]
fn ensure_node_exe_in_dir(dir: &std::path::Path) {
    let node_exe = dir.join("node.exe");
    if node_exe.exists() {
        return;
    }
    // Try node64.exe first (most common on 64-bit), then node32.exe
    for alt in &["node64.exe", "node32.exe"] {
        let alt_path = dir.join(alt);
        if alt_path.exists() {
            // Create a hard link so `node` resolves correctly in PATH
            if let Err(e) = fs::hard_link(&alt_path, &node_exe) {
                println!(
                    "[nvm-compat] Failed to hard-link {} -> node.exe: {}",
                    alt, e
                );
                // Fallback: try a copy
                if let Err(e2) = fs::copy(&alt_path, &node_exe) {
                    println!("[nvm-compat] Failed to copy {} -> node.exe: {}", alt, e2);
                }
            }
            return;
        }
    }
}

fn resolve_terminal_node_dir(node_path: &str) -> Option<String> {
    let trimmed = node_path.trim();
    if trimmed.is_empty() {
        return None;
    }

    let path = std::path::Path::new(trimmed);
    if path.is_file() {
        return path
            .parent()
            .map(|parent| parent.to_string_lossy().to_string());
    }

    if path.is_dir() {
        #[cfg(target_os = "windows")]
        {
            ensure_node_exe_in_dir(path);
            if path.join("node.exe").exists() {
                return Some(trimmed.to_string());
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            if path.join("node").exists() {
                return Some(trimmed.to_string());
            }
        }

        let bin_dir = path.join("bin");
        #[cfg(target_os = "windows")]
        if bin_dir.is_dir() {
            ensure_node_exe_in_dir(&bin_dir);
            if bin_dir.join("node.exe").exists() {
                return Some(bin_dir.to_string_lossy().to_string());
            }
        }

        #[cfg(not(target_os = "windows"))]
        if bin_dir.join("node").exists() {
            return Some(bin_dir.to_string_lossy().to_string());
        }
    }

    Some(trimmed.to_string())
}

/// 判断某个 PATH 目录是否包含 Node/npm 相关工具入口。
/// 用于过滤原始 PATH 中其它 Node 版本的目录，防止 npm/npx 等命中错误的 Node。
fn dir_has_node_tools(dir: &str) -> bool {
    let p = std::path::Path::new(dir);
    if !p.is_dir() {
        return false;
    }

    #[cfg(target_os = "windows")]
    {
        // Windows: 检查 node.exe / npm.cmd / npm.exe / npx.cmd / pnpm.cmd / yarn.cmd / cnpm.cmd
        let names = [
            "node.exe", "npm.cmd", "npm.exe", "npx.cmd", "pnpm.cmd", "yarn.cmd", "cnpm.cmd",
        ];
        names.iter().any(|n| p.join(n).exists())
    }

    #[cfg(not(target_os = "windows"))]
    {
        // Unix: 检查 node / npm / npx / pnpm / yarn / cnpm
        let names = ["node", "npm", "npx", "pnpm", "yarn", "cnpm"];
        names.iter().any(|n| p.join(n).exists())
    }
}

/// 从 PATH 中过滤掉 Node/npm 工具目录，仅保留普通目录。
fn filter_path_entries(node_dir: &str, path_value: &str) -> String {
    #[cfg(target_os = "windows")]
    let separator = ";";
    #[cfg(not(target_os = "windows"))]
    let separator = ":";

    let node_dir_normalized = normalize_path_str(node_dir);

    let filtered: Vec<&str> = path_value
        .split(separator)
        .filter(|entry| {
            let entry_trimmed = entry.trim();
            if entry_trimmed.is_empty() {
                return false;
            }
            // 当前项目 nodeDir 会在最终 PATH 最前面单独注入，这里跳过避免重复。
            if normalize_path_str(entry_trimmed) == node_dir_normalized {
                return false;
            }
            // 含有 Node/npm 工具入口的目录 → 过滤
            if dir_has_node_tools(entry_trimmed) {
                return false;
            }
            // 普通目录 → 保留
            true
        })
        .collect();

    filtered.join(separator)
}

/// 标准化路径字符串用于比较（小写 + 统一分隔符，仅 Windows 需要）
fn normalize_path_str(s: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        s.to_lowercase()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_string()
    }
    #[cfg(not(target_os = "windows"))]
    {
        s.trim_end_matches('/').to_string()
    }
}

/// 只注入选定的 Node 和显式 PM 来源，过滤其它版本残留的工具入口。
fn build_command_path_env(
    node_path: &str,
    pm_node_path: Option<&str>,
    current_path: &str,
) -> Option<String> {
    let Some(node_dir) = resolve_terminal_node_dir(node_path) else {
        return (!current_path.trim().is_empty()).then(|| current_path.to_string());
    };
    let mut entries = vec![node_dir.clone()];
    if let Some(pm_dir) = pm_node_path.and_then(resolve_terminal_node_dir) {
        if normalize_path_str(&pm_dir) != normalize_path_str(&node_dir) {
            entries.push(pm_dir);
        }
    }
    let filtered = filter_path_entries(&node_dir, current_path);
    if !filtered.is_empty() {
        entries.push(filtered);
    }

    #[cfg(target_os = "windows")]
    let separator = ";";
    #[cfg(not(target_os = "windows"))]
    let separator = ":";

    Some(entries.join(separator))
}

fn build_terminal_path_env(node_path: &str) -> Option<String> {
    let current_path = system_node::latest_effective_path();
    let node_dir = resolve_terminal_node_dir(node_path);

    if node_dir.is_none() {
        return (!current_path.trim().is_empty()).then_some(current_path);
    }
    let node_dir = node_dir?;

    #[cfg(target_os = "windows")]
    let separator = ";";
    #[cfg(not(target_os = "windows"))]
    let separator = ":";

    // 打开终端只注入项目 Node 路径，不再扫描其它 NVM 目录兜底包管理器。
    // 同时过滤原始 PATH 中其它 Node/npm 目录，避免 npm 版本错配。
    let filtered = filter_path_entries(&node_dir, &current_path);

    if filtered.is_empty() {
        node_dir.clone()
    } else {
        format!("{}{}{}", node_dir, separator, filtered)
    }
    .into()
}

#[cfg(target_os = "windows")]
fn escape_for_cmd_double_quotes(value: &str) -> String {
    value.replace('"', "\"\"")
}

#[cfg(target_os = "windows")]
fn escape_for_powershell_single_quotes(value: &str) -> String {
    value.replace('\'', "''")
}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
fn escape_for_bash_single_quotes(value: &str) -> String {
    value.replace('\'', "'\\''")
}

/// 解析项目 Node 目录下是否存在可用的 npm-cli.js（用于绕过被损坏的 npm.cmd / npm 软链）。
/// 在 nvm-windows 等环境下，npm.cmd 内部会指向 `%~dp0\node_modules\npm`，若该目录被其它版本的 junction 覆盖，
/// 直接 `npm -v` 会加载错误版本的 npm-cli.js。这里给出 npm-cli.js 的真实路径，让上层用 `node "<abs>" -v` 绕过。
fn resolve_npm_cli_js(node_dir: &str) -> Option<String> {
    if node_dir.is_empty() {
        return None;
    }
    let p = std::path::Path::new(node_dir);

    let primary = p
        .join("node_modules")
        .join("npm")
        .join("bin")
        .join("npm-cli.js");
    if primary.exists() {
        return Some(primary.to_string_lossy().to_string());
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Some(parent) = p.parent() {
            let lib_cli = parent
                .join("lib")
                .join("node_modules")
                .join("npm")
                .join("bin")
                .join("npm-cli.js");
            if lib_cli.exists() {
                return Some(lib_cli.to_string_lossy().to_string());
            }
        }
    }

    None
}

#[derive(Clone, Copy)]
enum StartupShell {
    PowerShell,
    Cmd,
    Bash,
}

/// 各 shell 的命令分隔符
fn shell_separator(shell: StartupShell) -> &'static str {
    match shell {
        StartupShell::PowerShell => "; ",
        StartupShell::Cmd => " && ",
        StartupShell::Bash => " && ",
    }
}

/// 按分隔符拼接命令片段，自动跳过空片段。
///
/// 非 node 项目的启动脚本为空，若直接 `format!("cd ... && {}", "")` 会产出
/// 悬空的 `&&` / `;`，在 CMD 与 bash 下都是语法错误。
fn join_shell_commands(parts: &[&str], sep: &str) -> String {
    parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(sep)
}

/// 构造打开终端时的版本检查命令，例如：`node -v && npm -v` 或 `node -v ; node "C:/.../npm-cli.js" -v`。
/// - 对 npm：若项目 Node 目录下能定位到 npm-cli.js 的真实路径，则用 `node "<abs>" -v` 直接调用，绕过 npm.cmd 软链问题。
/// - 其它 PM：使用 `<pm> -v`，依赖 PATH 已被注入为项目 Node 目录。
/// - **包管理器为空：返回空串，终端只做 cd 不做任何版本注入。**
///   非 node 项目（Go/Rust/Python 等）由前端传空包管理器走这条分支——
///   对它们输出 `node -v` 既无意义，在未装 Node 的机器上还会报错刷屏。
fn build_startup_check(node_dir: &str, package_manager: &str, shell: StartupShell) -> String {
    let pm = package_manager.trim();
    let sep = shell_separator(shell);

    if pm.is_empty() {
        return String::new();
    }

    // 仅对 npm 做绝对路径绕过
    if pm.eq_ignore_ascii_case("npm") {
        if let Some(cli) = resolve_npm_cli_js(node_dir) {
            let cli_quoted = match shell {
                StartupShell::PowerShell => format!("'{}'", cli.replace('\'', "''")),
                StartupShell::Cmd => {
                    // CMD 下需要把单个 " 转义为 ""（在 cmd /C "..." 包裹中），上层会再做一层 escape_for_cmd_double_quotes
                    format!("\"{}\"", cli)
                }
                StartupShell::Bash => format!("'{}'", cli.replace('\'', "'\\''")),
            };
            return format!("node -v{}node {} -v", sep, cli_quoted);
        }
    }

    format!("node -v{}{} -v", sep, pm)
}

/// 构造 shell 别名命令，让用户手敲 `npm` 直接调用项目 Node 目录下的真实 npm-cli.js，
/// 绕过 npm.cmd（在 nvm-windows 软链损坏时会加载错版本的 npm-cli.js）。
/// 仅对 npm 生效；其它 PM 走 PATH 解析。
fn build_pm_alias(node_dir: &str, package_manager: &str, shell: StartupShell) -> String {
    let pm = package_manager.trim();
    if pm.is_empty() || !pm.eq_ignore_ascii_case("npm") {
        return String::new();
    }
    let cli = match resolve_npm_cli_js(node_dir) {
        Some(c) => c,
        None => return String::new(),
    };

    match shell {
        // PowerShell function 覆盖；$args 自动转发参数
        StartupShell::PowerShell => format!(
            "function npm {{ node '{}' @args }}",
            cli.replace('\'', "''")
        ),
        // CMD doskey 宏；$* 是 doskey 的全部参数占位符
        StartupShell::Cmd => format!("doskey npm=node \"{}\" $*", cli),
        // Bash/Git-Bash function
        StartupShell::Bash => format!("npm() {{ node '{}' \"$@\"; }}", cli.replace('\'', "'\\''")),
    }
}

/// 拼接 [别名 + 版本检查]：别名先生效，使后续 `npm` 也走正确 cli.js。
/// 非 node 项目两者均为空，返回空串。
fn build_startup_script(node_dir: &str, package_manager: &str, shell: StartupShell) -> String {
    let alias = build_pm_alias(node_dir, package_manager, shell);
    let check = build_startup_check(node_dir, package_manager, shell);
    join_shell_commands(&[&alias, &check], shell_separator(shell))
}

#[tauri::command]
pub fn open_in_terminal(
    path: String,
    terminal: String,
    node_path: String,
    package_manager: String,
) -> Result<(), String> {
    let resolved_node_dir = resolve_terminal_node_dir(&node_path).unwrap_or_default();
    #[cfg(target_os = "windows")]
    let startup_check_ps = build_startup_script(
        &resolved_node_dir,
        &package_manager,
        StartupShell::PowerShell,
    );
    #[cfg(target_os = "windows")]
    let startup_check_cmd =
        build_startup_script(&resolved_node_dir, &package_manager, StartupShell::Cmd);
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    let startup_check_bash =
        build_startup_script(&resolved_node_dir, &package_manager, StartupShell::Bash);
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    let _ = &resolved_node_dir;

    let terminal = terminal.trim().to_string();
    let terminal_key = terminal.to_lowercase();
    let terminal_path_env = build_terminal_path_env(&node_path);

    #[cfg(target_os = "windows")]
    {
        let win_path = path.replace('/', "\\");
        let win_path_cmd = escape_for_cmd_double_quotes(&win_path);
        let path_env_cmd = terminal_path_env
            .as_ref()
            .map(|value| escape_for_cmd_double_quotes(value));
        let win_path_ps = escape_for_powershell_single_quotes(&win_path);
        let path_env_ps = terminal_path_env
            .as_ref()
            .map(|value| escape_for_powershell_single_quotes(value));

        let terminal_executable_name = std::path::Path::new(&terminal)
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or(&terminal)
            .to_lowercase();
        let is_custom_executable =
            terminal.contains('\\') || terminal.contains('/') || terminal_key.ends_with(".exe");
        let is_windows_powershell = terminal_key == "powershell"
            || terminal_key == "powershell.exe"
            || terminal_executable_name == "powershell.exe";
        let is_pwsh = terminal_key == "pwsh"
            || terminal_key == "pwsh.exe"
            || terminal_executable_name == "pwsh.exe";

        match terminal_key.as_str() {
            _ if is_windows_powershell => {
                // 用 join 拼接：非 node 项目 startup_check 为空时不会留下悬空的 `;`
                let startup_script = join_shell_commands(
                    &[
                        &path_env_ps
                            .as_ref()
                            .map(|v| format!("$env:PATH='{}'", v))
                            .unwrap_or_default(),
                        &format!("Set-Location '{}'", win_path_ps),
                        &startup_check_ps,
                    ],
                    "; ",
                );
                let executable = if is_custom_executable {
                    terminal.as_str()
                } else {
                    "powershell"
                };
                // 直接启动 PowerShell，避免 `cmd /C start` 再解析一次 `-Command`，导致 PATH 脚本被截断。
                let mut command = Command::new(executable);
                command.args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NoExit",
                    "-Command",
                    &startup_script,
                ]);
                command.current_dir(&win_path);
                command.creation_flags(CREATE_NEW_CONSOLE);
                if let Some(path_env) = &terminal_path_env {
                    command.env("PATH", path_env);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            _ if is_pwsh => {
                let startup_script = join_shell_commands(
                    &[
                        &path_env_ps
                            .as_ref()
                            .map(|v| format!("$env:PATH='{}'", v))
                            .unwrap_or_default(),
                        &format!("Set-Location '{}'", win_path_ps),
                        &startup_check_ps,
                    ],
                    "; ",
                );
                let executable = if is_custom_executable {
                    terminal.as_str()
                } else {
                    "pwsh"
                };
                let mut command = Command::new(executable);
                command.args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NoExit",
                    "-Command",
                    &startup_script,
                ]);
                command.current_dir(&win_path);
                command.creation_flags(CREATE_NEW_CONSOLE);
                if let Some(path_env) = &terminal_path_env {
                    command.env("PATH", path_env);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            "windows-terminal" => {
                let mut command = Command::new("wt");
                let startup_command = join_shell_commands(
                    &[
                        &path_env_cmd
                            .as_ref()
                            .map(|v| format!("set \"PATH={}\"", v))
                            .unwrap_or_default(),
                        // wt 已用 -d 切到目标目录，这里仅在需要改 PATH 时补一次 cd 保证同一会话内生效
                        &path_env_cmd
                            .as_ref()
                            .map(|_| format!("cd /d \"{}\"", win_path_cmd))
                            .unwrap_or_default(),
                        &startup_check_cmd,
                    ],
                    " && ",
                );
                if startup_command.is_empty() {
                    // 非 node 项目且无需改 PATH：直接开一个干净的 cmd，不带 /K 命令
                    command.args(["-d", &win_path, "cmd"]);
                } else {
                    command.args(["-d", &win_path, "cmd", "/K", &startup_command]);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            "git-bash" => {
                if let Some(git_bash_path) = get_git_bash_path() {
                    let mut command = Command::new("cmd");
                    command.args([
                        "/C",
                        "start",
                        "",
                        &git_bash_path,
                        &format!("--cd={}", win_path),
                    ]);
                    if let Some(path_env) = &path_env_cmd {
                        command.env("PATH", path_env);
                    }
                    command.spawn().map_err(|e| e.to_string())?;
                } else {
                    // Fallback: try to run bash in a new CMD window that stays open if bash fails
                    let mut command = Command::new("cmd");
                    let bash_inner = join_shell_commands(&[&startup_check_bash, "exec bash"], "; ");
                    let startup_command = join_shell_commands(
                        &[
                            &path_env_cmd
                                .as_ref()
                                .map(|v| format!("set \"PATH={}\"", v))
                                .unwrap_or_default(),
                            &format!("cd /d \"{}\"", win_path_cmd),
                            &format!("bash -c \"{}\"", bash_inner.replace('"', "\\\"")),
                        ],
                        " && ",
                    );
                    command.args(["/K", &startup_command]);
                    command.spawn().map_err(|e| e.to_string())?;
                }
            }
            "cmder" => {
                let mut command = Command::new("cmd");
                let startup_command = join_shell_commands(
                    &[
                        &path_env_cmd
                            .as_ref()
                            .map(|v| format!("set \"PATH={}\"", v))
                            .unwrap_or_default(),
                        &format!("cd /d \"{}\"", win_path_cmd),
                        "cmder",
                        &startup_check_cmd,
                    ],
                    " && ",
                );
                command.args(["/C", "start", "", "cmd", "/K", &startup_command]);
                command.spawn().map_err(|e| e.to_string())?;
            }
            _ => {
                // Check if terminal is a custom executable path
                if terminal.contains('\\')
                    || terminal.contains('/')
                    || terminal_key.ends_with(".exe")
                {
                    let mut command = Command::new(&terminal);
                    command.current_dir(&win_path);
                    if let Some(path_env) = &terminal_path_env {
                        command.env("PATH", path_env);
                    }
                    command.spawn().map_err(|e| {
                        format!("Failed to launch custom terminal '{}': {}", terminal, e)
                    })?;
                } else {
                    // CMD (Default)
                    let mut command = Command::new("cmd");
                    let startup_command = join_shell_commands(
                        &[
                            &path_env_cmd
                                .as_ref()
                                .map(|v| format!("set \"PATH={}\"", v))
                                .unwrap_or_default(),
                            &format!("cd /d \"{}\"", win_path_cmd),
                            &startup_check_cmd,
                        ],
                        " && ",
                    );
                    command.args(["/C", "start", "", "cmd", "/K", &startup_command]);
                    command.spawn().map_err(|e| e.to_string())?;
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        match terminal_key.as_str() {
            "iterm2" => {
                let mut command = Command::new("open");
                command.args(&["-a", "iTerm", &path]);
                if let Some(path_env) = &terminal_path_env {
                    command.env("PATH", path_env);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            _ => {
                if terminal.contains('/') {
                    let mut command = Command::new(&terminal);
                    command.current_dir(&path);
                    if let Some(path_env) = &terminal_path_env {
                        command.env("PATH", path_env);
                    }
                    command.spawn().map_err(|e| {
                        format!("Failed to launch custom terminal '{}': {}", terminal, e)
                    })?;
                } else {
                    let mut command = Command::new("open");
                    command.args(&["-a", "Terminal", &path]);
                    if let Some(path_env) = &terminal_path_env {
                        command.env("PATH", path_env);
                    }
                    command.spawn().map_err(|e| e.to_string())?;
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        // 非 node 项目 startup_check_bash 为空，用 join 跳过空段，避免 `; ; exec bash` 这类语法错误
        let bash_inner = join_shell_commands(&[&startup_check_bash, "exec bash"], "; ");
        let shell_command = join_shell_commands(
            &[
                &format!("cd '{}'", path.replace('\'', "'\\''")),
                &startup_check_bash,
                "exec bash",
            ],
            " ; ",
        );
        let xfce_inline = format!("bash -c '{}'", bash_inner.replace('\'', "'\\''"));
        match terminal_key.as_str() {
            "gnome-terminal" => {
                let mut command = Command::new("gnome-terminal");
                command.args(&[
                    "--working-directory",
                    &path,
                    "--",
                    "bash",
                    "-c",
                    &bash_inner,
                ]);
                if let Some(path_env) = &terminal_path_env {
                    command.env("PATH", path_env);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            "konsole" => {
                let mut command = Command::new("konsole");
                command.args(&["--workdir", &path, "-e", "bash", "-c", &bash_inner]);
                if let Some(path_env) = &terminal_path_env {
                    command.env("PATH", path_env);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            "xfce4-terminal" => {
                let mut command = Command::new("xfce4-terminal");
                command.args(&["--working-directory", &path, "-e", &xfce_inline]);
                if let Some(path_env) = &terminal_path_env {
                    command.env("PATH", path_env);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            "alacritty" => {
                let mut command = Command::new("alacritty");
                command.args(&[
                    "--working-directory",
                    &path,
                    "-e",
                    "bash",
                    "-c",
                    &bash_inner,
                ]);
                if let Some(path_env) = &terminal_path_env {
                    command.env("PATH", path_env);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            "kitty" => {
                let mut command = Command::new("kitty");
                command.args(&["--directory", &path, "bash", "-c", &bash_inner]);
                if let Some(path_env) = &terminal_path_env {
                    command.env("PATH", path_env);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            _ => {
                if terminal.contains('/') {
                    let mut command = Command::new(&terminal);
                    command.current_dir(&path);
                    if let Some(path_env) = &terminal_path_env {
                        command.env("PATH", path_env);
                    }
                    command.spawn().map_err(|e| {
                        format!("Failed to launch custom terminal '{}': {}", terminal, e)
                    })?;
                } else {
                    let mut command = Command::new("x-terminal-emulator");
                    command.args(&["-e", "bash", "-lc", &shell_command]);
                    if let Some(path_env) = &terminal_path_env {
                        command.env("PATH", path_env);
                    }
                    command.spawn().map_err(|e| e.to_string())?;
                }
            }
        }
    }

    Ok(())
}

#[tauri::command]
pub fn open_folder(path: String) -> Result<(), String> {
    let path = validate_open_path(&path)?;

    #[cfg(target_os = "windows")]
    Command::new("explorer.exe")
        .arg(&path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;

    #[cfg(target_os = "macos")]
    Command::new("open")
        .arg(&path)
        .spawn()
        .map_err(|e| e.to_string())?;

    #[cfg(target_os = "linux")]
    Command::new("xdg-open")
        .arg(&path)
        .spawn()
        .map_err(|e| e.to_string())?;

    Ok(())
}

fn validate_open_path(path: &str) -> Result<String, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Path is empty".to_string());
    }
    let target = std::path::Path::new(trimmed);
    if !target.exists() {
        return Err(format!("Path does not exist: {trimmed}"));
    }
    Ok(target.to_string_lossy().into_owned())
}

fn validate_existing_absolute_path(path: &str) -> Result<std::path::PathBuf, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Path is empty".to_string());
    }
    let target = std::path::Path::new(trimmed);
    if !target.is_absolute() {
        return Err(format!("Path must be absolute: {trimmed}"));
    }
    if !target.exists() {
        return Err(format!("Path does not exist: {trimmed}"));
    }
    Ok(target.to_path_buf())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RevealTarget {
    Select(std::path::PathBuf),
    OpenDirectory(std::path::PathBuf),
}

fn nearest_existing_directory(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut cursor = path.to_path_buf();
    loop {
        if cursor.is_dir() {
            return Some(cursor);
        }
        if !cursor.pop() {
            return None;
        }
    }
}

fn resolve_reveal_target(path: &str) -> Result<RevealTarget, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Path is empty".to_string());
    }
    let target = std::path::Path::new(trimmed);
    if !target.is_absolute() {
        return Err(format!("Path must be absolute: {trimmed}"));
    }
    if target.exists() {
        return Ok(RevealTarget::Select(target.to_path_buf()));
    }

    let parent = target
        .parent()
        .and_then(nearest_existing_directory)
        .ok_or_else(|| format!("Unable to find an existing parent directory for: {trimmed}"))?;
    Ok(RevealTarget::OpenDirectory(parent))
}

#[cfg(target_os = "windows")]
fn windows_reveal_args(target: &RevealTarget) -> Vec<std::ffi::OsString> {
    match target {
        RevealTarget::Select(path) => vec![
            std::ffi::OsString::from("/select,"),
            path.as_os_str().to_os_string(),
        ],
        RevealTarget::OpenDirectory(path) => vec![path.as_os_str().to_os_string()],
    }
}

#[cfg(target_os = "windows")]
fn open_path_with_default_app(path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let operation: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let file: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result as isize;
    if code <= 32 {
        return Err(format!(
            "ShellExecuteW failed for {} (code {code})",
            path.display()
        ));
    }
    Ok(())
}

#[tauri::command]
pub fn open_path(path: String) -> Result<(), String> {
    let target = validate_existing_absolute_path(&path)?;

    #[cfg(target_os = "windows")]
    {
        return open_path_with_default_app(&target);
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(target.as_os_str())
            .spawn()
            .map_err(|e| e.to_string())?;
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(target.as_os_str())
            .spawn()
            .map_err(|e| e.to_string())?;
        return Ok(());
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = target;
        Err("Opening paths is not supported on this platform".to_string())
    }
}

#[tauri::command]
pub fn reveal_in_folder(path: String) -> Result<(), String> {
    let target = resolve_reveal_target(&path)?;

    #[cfg(target_os = "windows")]
    {
        let args = windows_reveal_args(&target);
        Command::new("explorer.exe")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "macos")]
    match target {
        RevealTarget::Select(path) => {
            let path = path.to_string_lossy().into_owned();
            Command::new("open")
                .args(["-R", &path])
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        RevealTarget::OpenDirectory(path) => {
            Command::new("open")
                .arg(path.as_os_str())
                .spawn()
                .map_err(|e| e.to_string())?;
        }
    }

    #[cfg(target_os = "linux")]
    {
        let parent = match target {
            RevealTarget::Select(path) => path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or(path),
            RevealTarget::OpenDirectory(path) => path,
        };
        Command::new("xdg-open")
            .arg(parent.as_os_str())
            .spawn()
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    let url = validate_external_url(&url)?;
    #[cfg(target_os = "windows")]
    {
        Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "macos")]
    Command::new("open")
        .arg(&url)
        .spawn()
        .map_err(|e| e.to_string())?;

    #[cfg(target_os = "linux")]
    Command::new("xdg-open")
        .arg(&url)
        .spawn()
        .map_err(|e| e.to_string())?;

    Ok(())
}

fn validate_external_url(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    let lower = value.to_ascii_lowercase();
    let scheme_len = if lower.starts_with("http://") {
        7
    } else if lower.starts_with("https://") {
        8
    } else {
        return Err("Only http and https URLs can be opened externally".to_string());
    };

    let authority = value[scheme_len..]
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.is_empty()
        || authority
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("External URL must include a valid host".to_string());
    }

    Ok(value.to_string())
}

#[tauri::command]
pub fn install_pm(node_path: String, pm_name: String) -> Result<(), String> {
    let node_dir =
        resolve_terminal_node_dir(&node_path).ok_or_else(|| "Invalid node path".to_string())?;

    // Build the npm command using the specific Node version's npm
    #[cfg(target_os = "windows")]
    let (cmd_name, cmd_args) = {
        let node_exe = std::path::Path::new(&node_dir).join("node.exe");
        let npm_cli = std::path::Path::new(&node_dir)
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join("npm-cli.js");

        if node_exe.exists() && npm_cli.exists() {
            (
                node_exe.to_string_lossy().to_string(),
                vec![
                    npm_cli.to_string_lossy().to_string(),
                    "install".to_string(),
                    "-g".to_string(),
                    pm_name.clone(),
                ],
            )
        } else {
            (
                "npm".to_string(),
                vec!["install".to_string(), "-g".to_string(), pm_name.clone()],
            )
        }
    };

    #[cfg(not(target_os = "windows"))]
    let (cmd_name, cmd_args) = {
        let node_exe = std::path::Path::new(&node_dir).join("node");
        let npm_cli = std::path::Path::new(&node_dir)
            .join("lib")
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join("npm-cli.js");

        if node_exe.exists() && npm_cli.exists() {
            (
                node_exe.to_string_lossy().to_string(),
                vec![
                    npm_cli.to_string_lossy().to_string(),
                    "install".to_string(),
                    "-g".to_string(),
                    pm_name.clone(),
                ],
            )
        } else {
            (
                "npm".to_string(),
                vec!["install".to_string(), "-g".to_string(), pm_name.clone()],
            )
        }
    };

    let output = std::process::Command::new(&cmd_name)
        .args(&cmd_args)
        .current_dir(&node_dir)
        .output()
        .map_err(|e| format!("Failed to run npm install: {}", e))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        Err(format!("{}\n{}", stderr, stdout))
    }
}

/// 从包自身的 bin 元数据定位真实入口，不信任可能跨版本残留的启动脚本。
fn resolve_pm_cli(node_dir: &std::path::Path, pm: &str) -> Option<std::path::PathBuf> {
    let mut roots = vec![node_dir.join("node_modules")];
    if let Some(parent) = node_dir.parent() {
        roots.push(parent.join("lib").join("node_modules"));
    }
    let packages = if matches!(pm, "pnpm" | "yarn") {
        vec![pm, "corepack"]
    } else {
        vec![pm]
    };
    for root in roots {
        for package in &packages {
            let package_dir = root.join(package);
            let manifest = fs::read_to_string(package_dir.join("package.json"))
                .ok()
                .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok());
            let Some(manifest) = manifest else { continue };
            let Some(bin) = manifest.get("bin") else {
                continue;
            };
            let entry = bin
                .as_str()
                .or_else(|| bin.get(pm).and_then(|value| value.as_str()));
            if let Some(entry) = entry {
                let cli = package_dir.join(entry);
                if cli.is_file() {
                    return Some(cli);
                }
            }
        }
    }
    None
}

/// 检查指定 Node 目录下是否安装了指定包管理器。
/// 返回 (found, command_path)。
fn check_pm_in_node_dir(
    node_dir: &str,
    pm: &str,
    execution_node_dir: &str,
) -> (bool, Option<String>) {
    let dir = std::path::Path::new(node_dir);
    if !dir.exists() || !dir.is_dir() {
        return (false, None);
    }

    // 默认来源只借用 PM，执行入口时仍使用项目选择的 Node。
    if let Some(cli) = resolve_pm_cli(dir, pm) {
        #[cfg(target_os = "windows")]
        let node_name = "node.exe";
        #[cfg(not(target_os = "windows"))]
        let node_name = "node";
        let node = std::path::Path::new(execution_node_dir).join(node_name);
        return (
            true,
            Some(format!(
                "\"{}\" \"{}\"",
                node.to_string_lossy(),
                cli.to_string_lossy()
            )),
        );
    }

    #[cfg(target_os = "windows")]
    {
        // 检查 {pm}.cmd 或 {pm}.exe
        let pm_cmd = dir.join(format!("{}.cmd", pm));
        if pm_cmd.exists() {
            return (true, Some(format!("\"{}\"", pm_cmd.to_string_lossy())));
        }
        let pm_exe = dir.join(format!("{}.exe", pm));
        if pm_exe.exists() {
            return (true, Some(format!("\"{}\"", pm_exe.to_string_lossy())));
        }
        // npm 特殊：node_modules/npm/bin/npm-cli.js
        if pm == "npm" {
            let npm_cli = dir
                .join("node_modules")
                .join("npm")
                .join("bin")
                .join("npm-cli.js");
            if npm_cli.exists() {
                return (true, Some(npm_cli.to_string_lossy().to_string()));
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        // 检查 bin 目录下是否有 pm 可执行文件
        let pm_bin = dir.join(pm);
        if pm_bin.exists() {
            return (true, Some(format!("\"{}\"", pm_bin.to_string_lossy())));
        }
        // npm 特殊：lib/node_modules/npm/bin/npm-cli.js
        if pm == "npm" {
            let npm_cli_bin = dir
                .join("node_modules")
                .join("npm")
                .join("bin")
                .join("npm-cli.js");
            if npm_cli_bin.exists() {
                return (true, Some(npm_cli_bin.to_string_lossy().to_string()));
            }
            // 检查上级目录的 lib 结构（nvm 安装格式）
            if let Some(parent) = dir.parent() {
                let npm_cli_lib = parent
                    .join("lib")
                    .join("node_modules")
                    .join("npm")
                    .join("bin")
                    .join("npm-cli.js");
                if npm_cli_lib.exists() {
                    return (true, Some(npm_cli_lib.to_string_lossy().to_string()));
                }
            }
        }
    }

    (false, None)
}

/// 解析包管理器可用性。
/// 根据 source 决定在哪个 Node 目录中查找 PM。
#[tauri::command]
pub fn resolve_pm(
    node_path: String,
    default_node_path: String,
    package_manager: String,
    source: String,
) -> Result<PmResolveResult, String> {
    if package_manager.is_empty() {
        return Ok(PmResolveResult {
            available: true,
            command_path: None,
            reason: None,
        });
    }

    let check_path = if source == "default" {
        &default_node_path
    } else {
        &node_path
    };

    if check_path.is_empty() {
        let reason = if source == "default" {
            "default_node_unavailable".to_string()
        } else {
            "project_node_unavailable".to_string()
        };
        // npm 在无 Node 时仍不可用
        return Ok(PmResolveResult {
            available: false,
            command_path: None,
            reason: Some(reason),
        });
    }

    let check_dir = resolve_terminal_node_dir(check_path).unwrap_or_else(|| check_path.clone());
    let execution_node_dir =
        resolve_terminal_node_dir(&node_path).unwrap_or_else(|| check_dir.clone());
    let (found, cmd_path) = check_pm_in_node_dir(&check_dir, &package_manager, &execution_node_dir);

    if found {
        return Ok(PmResolveResult {
            available: true,
            command_path: cmd_path,
            reason: None,
        });
    }

    let reason = if source == "default" {
        "pm_not_installed_in_default_node".to_string()
    } else {
        "pm_not_installed_in_project_node".to_string()
    };

    Ok(PmResolveResult {
        available: false,
        command_path: None,
        reason: Some(reason),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /***********************pnpm 安装的非交互适配*********************/
    #[test]
    fn pnpm_install_gets_noninteractive_purge_flag() {
        assert_eq!(
            with_noninteractive_install_flag("pnpm install").as_deref(),
            Some("pnpm install --config.confirm-modules-purge=false")
        );
        // 内置安装命令走的是解析后的 PM 入口（corepack js / nvm cjs）
        assert_eq!(
            with_noninteractive_install_flag(
                "\"D:\\nvm\\v24.14.1\\node.exe\" \"D:\\nvm\\v24.14.1\\node_modules\\corepack\\dist\\pnpm.js\" install"
            )
            .as_deref(),
            Some(
                "\"D:\\nvm\\v24.14.1\\node.exe\" \"D:\\nvm\\v24.14.1\\node_modules\\corepack\\dist\\pnpm.js\" install --config.confirm-modules-purge=false"
            )
        );
        assert!(with_noninteractive_install_flag("pnpm i").is_some());
        assert!(with_noninteractive_install_flag("pnpm add lodash").is_some());
        assert!(with_noninteractive_install_flag("pnpm.cmd install").is_some());
    }

    #[test]
    fn non_pnpm_or_compound_commands_are_untouched() {
        for command in [
            "npm install",
            "yarn install",
            "pnpm run dev",
            "pnpm dlx foo",
            "pnpm install && pnpm build",
            "pnpm install | tee log.txt",
        ] {
            assert_eq!(
                with_noninteractive_install_flag(command),
                None,
                "不应改写：{command}"
            );
        }
    }

    /***********************自定义命令运行环境*********************/
    #[test]
    fn custom_command_path_ignores_stale_node_and_corepack_entries() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project node");
        let stale = temp.path().join("old-node20");
        let pm = temp.path().join("default node");
        let tools = temp.path().join("tools");
        for directory in [&project, &stale, &pm, &tools] {
            fs::create_dir(directory).unwrap();
        }
        #[cfg(target_os = "windows")]
        let node_name = "node.exe";
        #[cfg(not(target_os = "windows"))]
        let node_name = "node";
        for directory in [&project, &stale, &pm] {
            fs::write(directory.join(node_name), b"").unwrap();
        }
        let original = std::env::join_paths([&stale, &project, &pm, &tools]).unwrap();
        let result = build_command_path_env(
            &project.join(node_name).to_string_lossy(),
            Some(&pm.to_string_lossy()),
            &original.to_string_lossy(),
        )
        .unwrap();
        assert_eq!(
            std::env::split_paths(&result).collect::<Vec<_>>(),
            vec![project.clone(), pm, tools.clone()]
        );
        let result = build_command_path_env(
            &project.to_string_lossy(),
            Some(&project.to_string_lossy()),
            &original.to_string_lossy(),
        )
        .unwrap();
        assert_eq!(
            std::env::split_paths(&result).collect::<Vec<_>>(),
            vec![project, tools]
        );
        assert_eq!(
            build_command_path_env("", None, &original.to_string_lossy()).unwrap(),
            original.to_string_lossy()
        );
        assert!(build_command_path_env("", None, "").is_none());
    }

    #[test]
    fn pm_resolution_bypasses_stale_shim_and_uses_project_node() {
        let temp = tempfile::tempdir().unwrap();
        let pm_dir = temp.path().join("default node");
        let project = temp.path().join("project node");
        let corepack = pm_dir.join("node_modules").join("corepack");
        fs::create_dir_all(corepack.join("dist")).unwrap();
        fs::write(
            corepack.join("package.json"),
            br#"{"bin":{"pnpm":"dist/pnpm.js"}}"#,
        )
        .unwrap();
        let cli = corepack.join("dist/pnpm.js");
        fs::write(&cli, b"").unwrap();
        fs::write(
            pm_dir.join("pnpm.cmd"),
            b"missing old-node20/corepack/dist/pnpm.js",
        )
        .unwrap();
        let (found, command) = check_pm_in_node_dir(
            &pm_dir.to_string_lossy(),
            "pnpm",
            &project.to_string_lossy(),
        );
        assert!(found);
        #[cfg(target_os = "windows")]
        let node_name = "node.exe";
        #[cfg(not(target_os = "windows"))]
        let node_name = "node";
        assert_eq!(
            command.unwrap(),
            format!(
                "\"{}\" \"{}\"",
                project.join(node_name).to_string_lossy(),
                cli.to_string_lossy()
            )
        );
        let pnpm = pm_dir.join("node_modules").join("pnpm");
        fs::create_dir_all(pnpm.join("bin")).unwrap();
        fs::write(
            pnpm.join("package.json"),
            br#"{"bin":{"pnpm":"bin/pnpm.cjs"}}"#,
        )
        .unwrap();
        let direct_cli = pnpm.join("bin/pnpm.cjs");
        fs::write(&direct_cli, b"").unwrap();
        assert_eq!(resolve_pm_cli(&pm_dir, "pnpm"), Some(direct_cli.clone()));
        fs::remove_file(direct_cli).unwrap();
        assert_eq!(resolve_pm_cli(&pm_dir, "pnpm"), Some(cli));
    }

    /***********************shell 片段拼接*********************/

    #[test]
    fn join_shell_commands_skips_empty_parts() {
        // 空片段必须被跳过，否则会产出悬空的 `&&` / `;`，在 CMD 与 bash 下都是语法错误
        assert_eq!(
            join_shell_commands(&["cd /d \"C:\\app\"", ""], " && "),
            "cd /d \"C:\\app\""
        );
        assert_eq!(join_shell_commands(&["", "exec bash"], "; "), "exec bash");
        assert_eq!(join_shell_commands(&["", ""], " && "), "");
        assert_eq!(
            join_shell_commands(&["a", "  ", "b"], " && "),
            "a && b",
            "只含空白的片段同样应被跳过"
        );
    }

    /***********************非 node 项目不注入版本*********************/

    #[test]
    fn empty_package_manager_produces_no_startup_script() {
        // 非 node 项目（Go/Rust/Python…）由前端传空包管理器，
        // 终端应只做 cd，不输出 `node -v`——在未装 Node 的机器上那会直接报错。
        for shell in [
            StartupShell::PowerShell,
            StartupShell::Cmd,
            StartupShell::Bash,
        ] {
            assert_eq!(
                build_startup_check("", "", shell),
                "",
                "空包管理器不应产生任何版本检查命令"
            );
            assert_eq!(
                build_startup_script("", "", shell),
                "",
                "空包管理器不应产生任何启动脚本"
            );
        }
    }

    #[test]
    fn whitespace_only_package_manager_is_treated_as_empty() {
        assert_eq!(build_startup_script("", "   ", StartupShell::Cmd), "");
    }

    #[test]
    fn open_folder_rejects_empty_and_missing_paths_but_accepts_files() {
        assert!(validate_open_path("").is_err());
        assert!(validate_open_path("missing-folder").is_err());
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file.txt");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(
            validate_open_path(&file.to_string_lossy()).unwrap(),
            file.to_string_lossy()
        );
        assert_eq!(
            validate_open_path(&temp.path().to_string_lossy()).unwrap(),
            temp.path().to_string_lossy()
        );
    }

    #[test]
    fn open_path_rejects_empty_relative_and_missing_paths() {
        assert!(validate_existing_absolute_path("").is_err());
        assert!(validate_existing_absolute_path("relative/file.txt").is_err());
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing.txt");
        assert!(validate_existing_absolute_path(&missing.to_string_lossy()).is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn open_path_accepts_existing_windows_paths_with_spaces_and_unicode() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("Project Folder 目录");
        std::fs::create_dir(&directory).unwrap();
        let file = directory.join("许可证 文件.txt");
        std::fs::write(&file, b"text").unwrap();

        assert_eq!(
            validate_existing_absolute_path(&file.to_string_lossy()).unwrap(),
            file
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_reveal_file_uses_separate_select_argument() {
        let path = std::path::PathBuf::from(r"C:\Project Folder\中文\LICENSE");
        let target = RevealTarget::Select(path.clone());
        assert_eq!(
            windows_reveal_args(&target),
            vec![
                std::ffi::OsString::from("/select,"),
                path.as_os_str().to_os_string(),
            ]
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_reveal_directory_selects_existing_directory() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("src 目录");
        std::fs::create_dir(&directory).unwrap();
        let target = resolve_reveal_target(&directory.to_string_lossy()).unwrap();

        assert_eq!(target, RevealTarget::Select(directory.clone()));
        assert_eq!(
            windows_reveal_args(&target),
            vec![
                std::ffi::OsString::from("/select,"),
                directory.as_os_str().to_os_string(),
            ]
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn reveal_missing_target_uses_nearest_existing_parent_directory() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("src");
        std::fs::create_dir(&directory).unwrap();
        let missing = directory.join("removed").join("LICENSE");
        let target = resolve_reveal_target(&missing.to_string_lossy()).unwrap();

        assert_eq!(target, RevealTarget::OpenDirectory(directory.clone()));
        assert_eq!(
            windows_reveal_args(&target),
            vec![directory.as_os_str().to_os_string()]
        );
    }

    #[test]
    fn external_url_validation_allows_only_http_and_https() {
        assert_eq!(
            validate_external_url(" https://example.com/a ").unwrap(),
            "https://example.com/a"
        );
        assert_eq!(
            validate_external_url("http://localhost:1420").unwrap(),
            "http://localhost:1420"
        );
        for unsafe_url in [
            "javascript:alert(1)",
            "file:///tmp/a",
            "shell:open",
            "https://",
            "http:// a",
        ] {
            assert!(
                validate_external_url(unsafe_url).is_err(),
                "unexpectedly accepted {unsafe_url}"
            );
        }
    }

    /***********************node 项目仍注入版本*********************/

    #[test]
    fn node_project_still_gets_version_check() {
        // node_dir 为空时定位不到 npm-cli.js，回退为 `<pm> -v`，仍必须输出版本
        let cmd = build_startup_script("", "npm", StartupShell::Cmd);
        assert_eq!(cmd, "node -v && npm -v");

        let ps = build_startup_script("", "pnpm", StartupShell::PowerShell);
        assert_eq!(ps, "node -v; pnpm -v", "PowerShell 用 `;` 作为分隔符");
    }

    #[test]
    fn non_npm_package_manager_uses_path_resolution() {
        // 只有 npm 需要绕过 npm.cmd 软链问题，其它 PM 直接依赖注入的 PATH
        assert_eq!(build_pm_alias("", "yarn", StartupShell::Cmd), "");
        assert_eq!(
            build_startup_script("", "yarn", StartupShell::Bash),
            "node -v && yarn -v"
        );
    }

    #[test]
    fn stream_decoder_emits_partial_prompt_without_newline() {
        let mut decoder = StreamDecoder::new();
        let (lines, partial) = decoder.push(b"Your name: ");
        assert!(lines.is_empty());
        assert_eq!(partial.as_deref(), Some("Your name: "));
        let (lines, _) = decoder.push(b"ignored\nHello Tom\n");
        assert_eq!(lines, vec!["Your name: ignored", "Hello Tom"]);
        assert!(decoder.finish().is_none());
    }

    #[test]
    fn stream_decoder_keeps_incomplete_utf8() {
        let mut decoder = StreamDecoder::new();
        let (lines, partial) = decoder.push(&[0xe4, 0xbd]);
        assert!(lines.is_empty());
        assert!(partial.is_none());
        let (lines, partial) = decoder.push(&[0xa0, b'\n']);
        assert_eq!(lines, vec!["你"]);
        assert!(partial.is_none());
    }

    /// cmd 的中文报错和 JDK8 / Maven 输出都是 GBK，不能再显示成 “�”
    #[cfg(target_os = "windows")]
    #[test]
    fn stream_decoder_falls_back_to_gbk_for_windows_console() {
        let text = "'mvn' 不是内部或外部命令，也不是可运行的程序或批处理文件。";
        let (encoded, _, had_errors) = encoding_rs::GBK.encode(text);
        assert!(!had_errors, "测试文本应能用 GBK 完整编码");

        let mut bytes = encoded.into_owned();
        bytes.push(b'\n');

        let mut decoder = StreamDecoder::new();
        let (lines, _) = decoder.push(&bytes);
        assert_eq!(lines, vec![text]);
    }

    #[test]
    fn required_java_version_normalizes_pom_value() {
        let dir = std::env::temp_dir().join(format!(
            "project-manager-java-version-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pom.xml"),
            "<project><properties><java.version>1.8</java.version></properties></project>",
        )
        .unwrap();

        assert_eq!(
            required_java_version(dir.to_str().unwrap()),
            Some("8".to_string()),
            "1.8 应提示为 JDK 8"
        );

        std::fs::write(
            dir.join("pom.xml"),
            "<project><properties><maven.compiler.release>17</maven.compiler.release></properties></project>",
        )
        .unwrap();
        assert_eq!(
            required_java_version(dir.to_str().unwrap()),
            Some("17".to_string()),
        );

        std::fs::remove_dir_all(&dir).ok();
    }
}
