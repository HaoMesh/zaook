use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};

use crate::auth::{now_unix, random_hex};
use crate::config::TerminalConfig;
use crate::error::AppError;

pub const MAX_SESSIONS: usize = 8;
const OUTPUT_CHANNEL_CAPACITY: usize = 2048;
const READ_BUF_SIZE: usize = 8192;
const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;
const MIN_COLS: u16 = 20;
const MAX_COLS: u16 = 400;
const MIN_ROWS: u16 = 5;
const MAX_ROWS: u16 = 200;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CreateSessionBody {
    pub container: Option<String>,
    pub cwd: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub record: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub session_id: String,
    pub shell: String,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub recording: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionListItem {
    pub container: Option<String>,
    pub session_id: String,
    pub shell: String,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub recording: bool,
    pub alive: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionListData {
    pub items: Vec<SessionListItem>,
    pub max: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordStartData {
    pub recording: bool,
    pub file: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordStopData {
    pub recording: bool,
    pub file: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordingItem {
    pub name: String,
    pub size: u64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordingListData {
    pub items: Vec<RecordingItem>,
}

struct RecordingStore {
    dir: PathBuf,
    config: TerminalConfig,
    // 录制创建与清理互斥，避免删除其他会话仍在写入的文件。
    active: Mutex<HashSet<String>>,
}

struct AsciicastRecorder {
    store: Arc<RecordingStore>,
    file_name: String,
    writer: BufWriter<File>,
    started_at: Instant,
    bytes_written: u64,
    utf8_pending: Vec<u8>,
}

impl AsciicastRecorder {
    fn create(
        store: &Arc<RecordingStore>,
        session_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<Self, AppError> {
        fs::create_dir_all(&store.dir).map_err(recording_failed)?;
        let mut active = store.active.lock().map_err(recording_failed)?;

        let ts_unix = now_unix();
        let ts_str = format_utc_timestamp(ts_unix);
        let (file_name, file) = open_unique_cast_file(&store.dir, session_id, &ts_str)?;

        let mut writer = BufWriter::new(file);
        let header = serde_json::json!({
            "version": 2,
            "width": cols,
            "height": rows,
            "timestamp": ts_unix,
            "title": "zaook terminal",
        });
        let mut line = serde_json::to_string(&header).map_err(recording_failed)?;
        line.push('\n');
        writer
            .write_all(line.as_bytes())
            .map_err(recording_failed)?;
        writer.flush().map_err(recording_failed)?;

        active.insert(file_name.clone());
        Ok(Self {
            store: Arc::clone(store),
            file_name,
            writer,
            started_at: Instant::now(),
            bytes_written: line.len() as u64,
            utf8_pending: Vec::new(),
        })
    }

    fn write_output(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }

        let mut text = String::new();
        if self.utf8_pending.is_empty()
            && let Ok(s) = std::str::from_utf8(chunk)
        {
            return self.write_event(s);
        }

        self.utf8_pending.extend_from_slice(chunk);
        loop {
            match std::str::from_utf8(&self.utf8_pending) {
                Ok(s) => {
                    text.push_str(s);
                    self.utf8_pending.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0
                        && let Ok(valid) = std::str::from_utf8(&self.utf8_pending[..valid_up_to])
                    {
                        text.push_str(valid);
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            text.push('\u{FFFD}');
                            self.utf8_pending.drain(..valid_up_to + invalid_len);
                        }
                        None => {
                            self.utf8_pending.drain(..valid_up_to);
                            break;
                        }
                    }
                }
            }
        }

        if !text.is_empty() {
            self.write_event(&text)?;
        }
        Ok(())
    }

    fn write_event(&mut self, text: &str) -> std::io::Result<()> {
        let elapsed = (self.started_at.elapsed().as_secs_f64() * 1_000_000.0).round() / 1_000_000.0;
        let mut line =
            serde_json::to_string(&(elapsed, "o", text)).map_err(std::io::Error::other)?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;
        self.bytes_written += line.len() as u64;
        Ok(())
    }

    fn finish(mut self) -> std::io::Result<(String, u64)> {
        if !self.utf8_pending.is_empty() {
            let pending = std::mem::take(&mut self.utf8_pending);
            let lossy = String::from_utf8_lossy(&pending);
            if !lossy.is_empty() {
                let _ = self.write_event(&lossy);
            }
        }
        let flushed = self.writer.flush();
        drop(self.writer);
        let mut active = self.store.active.lock().unwrap_or_else(|e| e.into_inner());
        active.remove(&self.file_name);
        prune_old_recordings(&self.store.dir, self.store.config, &active);
        flushed?;
        Ok((self.file_name, self.bytes_written))
    }
}

pub struct TerminalSession {
    container: Option<String>,
    session_id: String,
    shell: String,
    cwd: String,
    created_at: i64,
    size: Mutex<(u16, u16)>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    writer_tx: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    output_tx: broadcast::Sender<Vec<u8>>,
    exit_tx: watch::Sender<Option<i32>>,
    alive: Arc<AtomicBool>,
    ws_attached: AtomicBool,
    recorder: Arc<Mutex<Option<AsciicastRecorder>>>,
}

impl TerminalSession {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn write_input(&self, data: Vec<u8>) -> Result<(), AppError> {
        let guard = self.writer_tx.lock().map_err(terminal_io)?;
        let Some(tx) = guard.as_ref() else {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "terminal_not_running",
                rust_i18n::t!("terminal.terminal_not_running").to_string(),
            ));
        };
        tx.send(data).map_err(|_| {
            AppError::api(
                StatusCode::CONFLICT,
                "terminal_not_running",
                rust_i18n::t!("terminal.terminal_not_running").to_string(),
            )
        })
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(u16, u16), AppError> {
        let (cols, rows) = normalize_size(Some(cols), Some(rows))?;
        let master = self.master.lock().map_err(terminal_io)?;
        master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(terminal_io)?;
        drop(master);

        let mut size = self.size.lock().map_err(terminal_io)?;
        *size = (cols, rows);
        Ok((cols, rows))
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Vec<u8>> {
        self.output_tx.subscribe()
    }

    pub fn subscribe_exit(&self) -> watch::Receiver<Option<i32>> {
        self.exit_tx.subscribe()
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn try_attach_ws(&self) -> Result<(), AppError> {
        if self
            .ws_attached
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            Ok(())
        } else {
            Err(AppError::api(
                StatusCode::CONFLICT,
                "terminal_busy",
                rust_i18n::t!("terminal.terminal_busy").to_string(),
            ))
        }
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
            .lock()
            .map(|g| *g)
            .unwrap_or((DEFAULT_COLS, DEFAULT_ROWS))
    }

    fn is_recording(&self) -> bool {
        self.recorder.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    pub fn info(&self) -> SessionInfo {
        let (cols, rows) = self.size();
        SessionInfo {
            session_id: self.session_id.clone(),
            shell: self.shell.clone(),
            cwd: self.cwd.clone(),
            cols,
            rows,
            recording: self.is_recording(),
            created_at: self.created_at,
        }
    }

    pub fn list_item(&self) -> SessionListItem {
        let (cols, rows) = self.size();
        SessionListItem {
            container: self.container.clone(),
            session_id: self.session_id.clone(),
            shell: self.shell.clone(),
            cwd: self.cwd.clone(),
            cols,
            rows,
            recording: self.is_recording(),
            alive: self.is_alive(),
            created_at: self.created_at,
        }
    }

    fn start_recording(&self, store: &Arc<RecordingStore>) -> Result<RecordStartData, AppError> {
        if !self.is_alive() {
            return Err(AppError::api(
                StatusCode::CONFLICT,
                "terminal_not_running",
                rust_i18n::t!("terminal.terminal_not_running").to_string(),
            ));
        }
        let mut guard = self.recorder.lock().map_err(recording_failed)?;
        if let Some(existing) = guard.as_ref() {
            return Ok(RecordStartData {
                recording: true,
                file: existing.file_name.clone(),
            });
        }
        let (cols, rows) = self.size();
        let rec = AsciicastRecorder::create(store, &self.session_id, cols, rows)?;
        let file = rec.file_name.clone();
        *guard = Some(rec);
        Ok(RecordStartData {
            recording: true,
            file,
        })
    }

    fn stop_recording(&self) -> Result<RecordStopData, AppError> {
        let mut guard = self.recorder.lock().map_err(recording_failed)?;
        let Some(rec) = guard.take() else {
            return Ok(RecordStopData {
                recording: false,
                file: String::new(),
                bytes: 0,
            });
        };
        let (file, bytes) = rec.finish().map_err(recording_failed)?;
        Ok(RecordStopData {
            recording: false,
            file,
            bytes,
        })
    }

    fn terminate(&self) {
        if let Ok(mut tx) = self.writer_tx.lock() {
            tx.take();
        }
        if let Ok(mut killer) = self.killer.lock() {
            let _ = killer.kill();
        }
        if let Ok(mut guard) = self.recorder.lock()
            && let Some(rec) = guard.take()
        {
            let _ = rec.finish();
        }
    }
}

struct TerminalManagerInner {
    recordings: Arc<RecordingStore>,
    max_sessions: usize,
    sessions: Mutex<HashMap<String, Arc<TerminalSession>>>,
}

impl TerminalManagerInner {
    fn close_all_inner(&self) {
        let drained: Vec<Arc<TerminalSession>> = match self.sessions.lock() {
            Ok(mut map) => map.drain().map(|(_, s)| s).collect(),
            Err(poisoned) => poisoned.into_inner().drain().map(|(_, s)| s).collect(),
        };
        for session in drained {
            session.terminate();
        }
    }
}

impl Drop for TerminalManagerInner {
    fn drop(&mut self) {
        self.close_all_inner();
    }
}

#[derive(Clone)]
pub struct TerminalManager {
    inner: Arc<TerminalManagerInner>,
}

impl TerminalManager {
    pub fn new(recordings_dir: PathBuf, config: TerminalConfig) -> Self {
        Self::with_limit(recordings_dir, config, MAX_SESSIONS)
    }

    fn with_limit(dir: PathBuf, config: TerminalConfig, max_sessions: usize) -> Self {
        let active = HashSet::new();
        prune_old_recordings(&dir, config, &active);
        Self {
            inner: Arc::new(TerminalManagerInner {
                recordings: Arc::new(RecordingStore {
                    dir,
                    config,
                    active: Mutex::new(active),
                }),
                max_sessions,
                sessions: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn create(&self, body: CreateSessionBody) -> Result<SessionInfo, AppError> {
        let canonical_cwd = validate_and_canonicalize_cwd(body.cwd.as_deref())?;
        let (cols, rows) = normalize_size(body.cols, body.rows)?;
        let record = body.record.unwrap_or(false);

        {
            let mut map = self.inner.sessions.lock().map_err(terminal_io)?;
            if map.len() >= self.inner.max_sessions {
                let dead_ids: Vec<String> = map
                    .iter()
                    .filter(|(_, s)| !s.is_alive())
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in dead_ids {
                    if let Some(s) = map.remove(&id) {
                        s.terminate();
                    }
                }
            }
            if map.len() >= self.inner.max_sessions {
                return Err(AppError::api(
                    StatusCode::TOO_MANY_REQUESTS,
                    "terminal_limit",
                    rust_i18n::t!("terminal.terminal_limit").to_string(),
                ));
            }
        }

        let (shell, mut cmd) = if let Some(id) = body.container.as_deref() {
            let mut cmd = CommandBuilder::new(crate::docker::binary());
            cmd.args([
                "exec",
                "-it",
                id,
                "sh",
                "-c",
                "command -v bash >/dev/null 2>&1 && exec bash || exec sh",
            ]);
            ("sh", cmd)
        } else {
            let shell = select_shell();
            let mut cmd = CommandBuilder::new(shell);
            if shell == "/bin/bash" {
                cmd.arg("-l");
            }
            (shell, cmd)
        };
        cmd.cwd(&canonical_cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("LANG", "C.UTF-8");
        cmd.env("HOME", "/root");
        cmd.env("USER", "root");
        cmd.env("SHELL", shell);

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(terminal_io)?;

        let mut child = pair.slave.spawn_command(cmd).map_err(terminal_io)?;
        drop(pair.slave);

        let killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader().map_err(terminal_io)?;
        let mut writer = pair.master.take_writer().map_err(terminal_io)?;

        let session_id = random_hex(16);
        let created_at = now_unix();
        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (output_tx, _) = broadcast::channel::<Vec<u8>>(OUTPUT_CHANNEL_CAPACITY);
        let (exit_tx, _) = watch::channel::<Option<i32>>(None);
        let alive = Arc::new(AtomicBool::new(true));
        let recorder = Arc::new(Mutex::new(None::<AsciicastRecorder>));

        let session = Arc::new(TerminalSession {
            container: body.container,
            session_id: session_id.clone(),
            shell: shell.to_string(),
            cwd: canonical_cwd.to_string_lossy().into_owned(),
            created_at,
            size: Mutex::new((cols, rows)),
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
            writer_tx: Mutex::new(Some(writer_tx)),
            output_tx: output_tx.clone(),
            exit_tx: exit_tx.clone(),
            alive: Arc::clone(&alive),
            ws_attached: AtomicBool::new(false),
            recorder: Arc::clone(&recorder),
        });

        // Writer thread
        std::thread::Builder::new()
            .name(format!("zaook-pty-w-{}", &session_id[..8]))
            .spawn(move || {
                while let Some(data) = writer_rx.blocking_recv() {
                    if writer.write_all(&data).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| {
                session.terminate();
                terminal_io(e)
            })?;

        // Reader thread (owns `child` exclusively for `wait()`)
        let reader_output_tx = output_tx;
        let reader_exit_tx = exit_tx;
        let reader_alive = alive;
        let reader_recorder = recorder;
        std::thread::Builder::new()
            .name(format!("zaook-pty-r-{}", &session_id[..8]))
            .spawn(move || {
                let mut buf = [0u8; READ_BUF_SIZE];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let chunk = buf[..n].to_vec();
                            if let Ok(mut guard) = reader_recorder.lock()
                                && let Some(rec) = guard.as_mut()
                            {
                                let _ = rec.write_output(&chunk);
                            }
                            let _ = reader_output_tx.send(chunk);
                        }
                    }
                }

                let exit_code = match child.wait() {
                    Ok(status) => status.exit_code() as i32,
                    Err(_) => -1,
                };

                if let Ok(mut guard) = reader_recorder.lock()
                    && let Some(rec) = guard.take()
                {
                    let _ = rec.finish();
                }

                reader_alive.store(false, Ordering::SeqCst);
                let _ = reader_exit_tx.send(Some(exit_code));
            })
            .map_err(|e| {
                session.terminate();
                terminal_io(e)
            })?;

        {
            let mut map = self.inner.sessions.lock().map_err(|e| {
                session.terminate();
                terminal_io(e)
            })?;
            if map.len() >= self.inner.max_sessions {
                let dead_ids: Vec<String> = map
                    .iter()
                    .filter(|(_, s)| !s.is_alive())
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in dead_ids {
                    if let Some(s) = map.remove(&id) {
                        s.terminate();
                    }
                }
            }
            if map.len() >= self.inner.max_sessions {
                session.terminate();
                return Err(AppError::api(
                    StatusCode::TOO_MANY_REQUESTS,
                    "terminal_limit",
                    rust_i18n::t!("terminal.terminal_limit").to_string(),
                ));
            }
            map.insert(session_id.clone(), Arc::clone(&session));
        }

        if record && let Err(err) = session.start_recording(&self.inner.recordings) {
            self.close(&session_id);
            return Err(err);
        }

        Ok(session.info())
    }

    pub fn get(&self, id: &str) -> Result<Arc<TerminalSession>, AppError> {
        let map = self.inner.sessions.lock().map_err(terminal_io)?;
        map.get(id).cloned().ok_or_else(|| {
            AppError::api(
                StatusCode::NOT_FOUND,
                "terminal_not_found",
                rust_i18n::t!("terminal.terminal_not_found").to_string(),
            )
        })
    }

    pub fn list(&self) -> SessionListData {
        let mut items: Vec<SessionListItem> = match self.inner.sessions.lock() {
            Ok(map) => map.values().map(|s| s.list_item()).collect(),
            Err(poisoned) => poisoned
                .into_inner()
                .values()
                .map(|s| s.list_item())
                .collect(),
        };
        items.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        SessionListData {
            items,
            max: self.inner.max_sessions,
        }
    }

    pub fn close(&self, id: &str) -> bool {
        let removed = match self.inner.sessions.lock() {
            Ok(mut map) => map.remove(id),
            Err(poisoned) => poisoned.into_inner().remove(id),
        };
        if let Some(session) = removed {
            session.terminate();
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn close_all(&self) {
        self.inner.close_all_inner();
    }

    pub fn start_recording(&self, id: &str) -> Result<RecordStartData, AppError> {
        let session = self.get(id)?;
        session.start_recording(&self.inner.recordings)
    }

    pub fn stop_recording(&self, id: &str) -> Result<RecordStopData, AppError> {
        let session = self.get(id)?;
        session.stop_recording()
    }

    pub fn list_recordings(&self) -> Result<RecordingListData, AppError> {
        if !self.inner.recordings.dir.exists() {
            return Ok(RecordingListData { items: Vec::new() });
        }

        let mut items = Vec::new();
        let entries = fs::read_dir(&self.inner.recordings.dir).map_err(recording_failed)?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !validate_recording_name(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let created_at = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            items.push(RecordingItem {
                name,
                size: meta.len(),
                created_at,
            });
        }

        items.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.name.cmp(&a.name))
        });

        Ok(RecordingListData { items })
    }

    pub fn read_recording(&self, name: &str) -> Result<String, AppError> {
        if !validate_recording_name(name) {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "terminal_invalid_name",
                rust_i18n::t!("terminal.terminal_invalid_name").to_string(),
            ));
        }

        let path = self.inner.recordings.dir.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(AppError::api(
                    StatusCode::NOT_FOUND,
                    "terminal_recording_not_found",
                    rust_i18n::t!("terminal.terminal_recording_not_found").to_string(),
                ));
            }
            Err(e) => return Err(recording_failed(e)),
        };

        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "terminal_invalid_name",
                rust_i18n::t!("terminal.terminal_invalid_name").to_string(),
            ));
        }

        fs::read_to_string(&path).map_err(recording_failed)
    }
}

pub fn validate_recording_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('.') || name.contains("..") {
        return false;
    }
    let Some(stem) = name.strip_suffix(".cast") else {
        return false;
    };
    if stem.is_empty() {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn select_shell() -> &'static str {
    if Path::new("/bin/bash").exists() {
        "/bin/bash"
    } else {
        "/bin/sh"
    }
}

fn validate_and_canonicalize_cwd(cwd: Option<&str>) -> Result<PathBuf, AppError> {
    let raw = match cwd {
        None => "/",
        Some(s) => {
            if s.is_empty() || !s.starts_with('/') || s.contains('\0') {
                return Err(AppError::api(
                    StatusCode::BAD_REQUEST,
                    "terminal_invalid_cwd",
                    rust_i18n::t!("terminal.terminal_invalid_cwd").to_string(),
                ));
            }
            s
        }
    };

    let canonical = fs::canonicalize(raw).map_err(|_| {
        AppError::api(
            StatusCode::BAD_REQUEST,
            "terminal_invalid_cwd",
            rust_i18n::t!("terminal.terminal_invalid_cwd").to_string(),
        )
    })?;

    if !canonical.is_dir() {
        return Err(AppError::api(
            StatusCode::BAD_REQUEST,
            "terminal_invalid_cwd",
            rust_i18n::t!("terminal.terminal_invalid_cwd").to_string(),
        ));
    }

    Ok(canonical)
}

fn normalize_size(cols: Option<u16>, rows: Option<u16>) -> Result<(u16, u16), AppError> {
    let cols = match cols {
        None => DEFAULT_COLS,
        Some(0) => {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "terminal_invalid_size",
                rust_i18n::t!("terminal.terminal_invalid_size").to_string(),
            ));
        }
        Some(v) => v.clamp(MIN_COLS, MAX_COLS),
    };
    let rows = match rows {
        None => DEFAULT_ROWS,
        Some(0) => {
            return Err(AppError::api(
                StatusCode::BAD_REQUEST,
                "terminal_invalid_size",
                rust_i18n::t!("terminal.terminal_invalid_size").to_string(),
            ));
        }
        Some(v) => v.clamp(MIN_ROWS, MAX_ROWS),
    };
    Ok((cols, rows))
}

fn open_unique_cast_file(
    dir: &Path,
    session_id: &str,
    ts_str: &str,
) -> Result<(String, File), AppError> {
    let base_name = format!("term-{session_id}-{ts_str}.cast");
    let base_path = dir.join(&base_name);
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&base_path)
    {
        Ok(file) => return Ok((base_name, file)),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(recording_failed(e)),
    }

    for suffix in 1u32..=9999 {
        let name = format!("term-{session_id}-{ts_str}-{suffix}.cast");
        let path = dir.join(&name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((name, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(recording_failed(e)),
        }
    }

    Err(AppError::api(
        StatusCode::INTERNAL_SERVER_ERROR,
        "terminal_recording_failed",
        rust_i18n::t!("terminal.terminal_recording_failed").to_string(),
    ))
}

fn should_prune(
    config: TerminalConfig,
    index: usize,
    modified: SystemTime,
    now: SystemTime,
) -> bool {
    (config.recordings_max_files > 0 && index >= config.recordings_max_files)
        || (config.recordings_max_age_days > 0
            && now.duration_since(modified).is_ok_and(|age| {
                age > Duration::from_secs(u64::from(config.recordings_max_age_days) * 86_400)
            }))
}

fn prune_old_recordings(dir: &Path, config: TerminalConfig, active: &HashSet<String>) {
    if config.recordings_max_files == 0 && config.recordings_max_age_days == 0 {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(%error, path = %dir.display(), "failed to scan terminal recordings");
            return;
        }
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|s| validate_recording_name(s) && !active.contains(s))
        {
            continue;
        }
        // DirEntry::metadata 不跟随符号链接，无法判断修改时间时保留文件。
        if let Ok(meta) = entry.metadata()
            && meta.is_file()
            && let Ok(modified) = meta.modified()
        {
            files.push((modified, name));
        }
    }
    if config.recordings_max_files > 0 && files.len() > config.recordings_max_files {
        files.sort_unstable_by(|a, b| b.cmp(a));
    }
    let now = SystemTime::now();
    for (index, (modified, name)) in files.into_iter().enumerate() {
        if should_prune(config, index, modified, now) {
            let path = dir.join(name);
            if let Err(error) = fs::remove_file(&path) {
                tracing::warn!(%error, path = %path.display(), "failed to delete terminal recording");
            }
        }
    }
}

fn format_utc_timestamp(unix_secs: i64) -> String {
    let secs = unix_secs.max(0);
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}{m:02}{d:02}-{hour:02}{minute:02}{second:02}")
}

fn terminal_io(err: impl std::fmt::Display) -> AppError {
    AppError::api(
        StatusCode::INTERNAL_SERVER_ERROR,
        "terminal_io",
        format!("{}: {err}", rust_i18n::t!("terminal.terminal_io")),
    )
}

fn recording_failed(err: impl std::fmt::Display) -> AppError {
    AppError::api(
        StatusCode::INTERNAL_SERVER_ERROR,
        "terminal_recording_failed",
        format!(
            "{}: {err}",
            rust_i18n::t!("terminal.terminal_recording_failed")
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("{prefix}-{}", random_hex(8)));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    async fn error_status_and_body(err: AppError) -> (StatusCode, String) {
        let resp = err.into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("read error body");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn wait_for_output(
        rx: &mut broadcast::Receiver<Vec<u8>>,
        needle: &str,
        timeout: Duration,
    ) -> String {
        let mut collected = String::new();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                panic!("timed out waiting for '{needle}', collected: {collected:?}");
            }
            match tokio::time::timeout(deadline - now, rx.recv()).await {
                Ok(Ok(chunk)) => {
                    collected.push_str(&String::from_utf8_lossy(&chunk));
                    if collected.contains(needle) {
                        return collected;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    panic!("broadcast closed before '{needle}', collected: {collected:?}");
                }
                Err(_) => {
                    panic!("timed out waiting for '{needle}', collected: {collected:?}");
                }
            }
        }
    }

    #[tokio::test]
    async fn test_session_io_and_close() {
        let tmp = TempDirGuard::new("zaook-term-io");
        let manager = TerminalManager::new(tmp.path.clone(), TerminalConfig::default());

        let info = manager
            .create(CreateSessionBody {
                cwd: Some("/tmp".to_string()),
                cols: Some(80),
                rows: Some(24),
                record: Some(false),
                container: None,
            })
            .expect("create session");

        let session = manager.get(&info.session_id).expect("get session");
        let mut rx = session.subscribe();

        session
            .write_input(b"echo ZAOOK_TERM_OK\n".to_vec())
            .expect("write input");

        let out = wait_for_output(&mut rx, "ZAOOK_TERM_OK", Duration::from_secs(5)).await;
        assert!(out.contains("ZAOOK_TERM_OK"));

        assert!(manager.close(&info.session_id));
        assert!(
            !manager
                .list()
                .items
                .iter()
                .any(|item| item.session_id == info.session_id)
        );
        // Repeated close must be idempotent
        assert!(!manager.close(&info.session_id));
    }

    #[tokio::test]
    async fn test_session_limit() {
        let tmp = TempDirGuard::new("zaook-term-limit");
        let manager = TerminalManager::with_limit(tmp.path.clone(), TerminalConfig::default(), 2);

        let s1 = manager
            .create(CreateSessionBody {
                cwd: Some("/tmp".to_string()),
                ..Default::default()
            })
            .expect("create s1");
        let s2 = manager
            .create(CreateSessionBody {
                cwd: Some("/tmp".to_string()),
                ..Default::default()
            })
            .expect("create s2");

        let err = manager
            .create(CreateSessionBody {
                cwd: Some("/tmp".to_string()),
                ..Default::default()
            })
            .expect_err("3rd session should fail");

        let (status, body) = error_status_and_body(err).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(body.contains("terminal_limit"), "body={body}");

        manager.close(&s1.session_id);
        manager.close(&s2.session_id);
    }

    #[tokio::test]
    async fn test_session_resize() {
        let tmp = TempDirGuard::new("zaook-term-resize");
        let manager = TerminalManager::new(tmp.path.clone(), TerminalConfig::default());

        let info = manager
            .create(CreateSessionBody {
                cwd: Some("/tmp".to_string()),
                cols: Some(80),
                rows: Some(24),
                record: Some(false),
                container: None,
            })
            .expect("create session");
        let session = manager.get(&info.session_id).expect("get session");

        let resized = session.resize(100, 30).expect("resize 100x30");
        assert_eq!(resized, (100, 30));
        assert_eq!(session.size(), (100, 30));

        let clamped = session.resize(10, 500).expect("resize clamped");
        assert_eq!(clamped, (20, 200));
        assert_eq!(session.size(), (20, 200));

        let err = session.resize(0, 24).expect_err("zero cols must fail");
        let (status, body) = error_status_and_body(err).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("terminal_invalid_size"), "body={body}");

        manager.close(&info.session_id);
    }

    #[tokio::test]
    async fn test_recording_format_and_rotation() {
        let tmp = TempDirGuard::new("zaook-term-rec");
        let config = TerminalConfig {
            recordings_max_files: 1,
            recordings_max_age_days: 0,
        };
        let manager = TerminalManager::new(tmp.path.clone(), config);

        let info = manager
            .create(CreateSessionBody {
                cwd: Some("/tmp".to_string()),
                cols: Some(80),
                rows: Some(24),
                record: Some(false),
                container: None,
            })
            .expect("create session");
        let session = manager.get(&info.session_id).expect("get session");
        let mut rx = session.subscribe();

        let started = manager
            .start_recording(&info.session_id)
            .expect("start recording");
        assert!(started.recording);
        let first_file = started.file.clone();

        session
            .write_input(b"echo ZAOOK_REC_OK\n".to_vec())
            .expect("write input");
        wait_for_output(&mut rx, "ZAOOK_REC_OK", Duration::from_secs(5)).await;

        let stopped = manager
            .stop_recording(&info.session_id)
            .expect("stop recording");
        assert!(!stopped.recording);
        assert_eq!(stopped.file, first_file);
        assert!(stopped.bytes > 0);

        let content = manager.read_recording(&first_file).expect("read recording");
        let mut lines = content.lines();
        let header_line = lines.next().expect("header line");
        let header: serde_json::Value =
            serde_json::from_str(header_line).expect("parse header json");
        assert_eq!(header["version"], 2);
        assert_eq!(header["width"], 80);
        assert_eq!(header["height"], 24);

        let mut combined = String::new();
        for line in lines {
            let ev: serde_json::Value = serde_json::from_str(line).expect("parse event json");
            let arr = ev.as_array().expect("event must be json array");
            assert_eq!(arr.len(), 3);
            assert!(arr[0].is_f64() || arr[0].is_u64());
            assert_eq!(arr[1], "o");
            combined.push_str(arr[2].as_str().expect("event text must be string"));
        }
        assert!(combined.contains("ZAOOK_REC_OK"), "combined={combined:?}");

        File::open(tmp.path.join(&first_file))
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        let second = manager.start_recording(&info.session_id).unwrap();
        assert!(tmp.path.join(&first_file).is_file());
        manager.stop_recording(&info.session_id).unwrap();
        let list = manager.list_recordings().unwrap();
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].name, second.file);
        assert!(!tmp.path.join(&first_file).exists());

        manager.close_all();
        assert!(manager.list().items.is_empty());
    }

    #[test]
    fn recording_retention_on_startup_uses_mtime_and_skips_links() {
        for (max_files, max_age, expected) in [
            (2, 0, &["b.cast", "a.cast"][..]),
            (0, 10, &["b.cast", "a.cast", "z.cast"]),
            (3, 3, &["b.cast", "a.cast"]),
            (1, 10, &["b.cast"]),
            (0, 0, &["b.cast", "a.cast", "z.cast", "c.cast"]),
        ] {
            let tmp = TempDirGuard::new("zaook-retention");
            let now = SystemTime::now();
            for (name, days) in [("a.cast", 2), ("b.cast", 1), ("c.cast", 40), ("z.cast", 5)] {
                let file = File::create(tmp.path.join(name)).unwrap();
                file.set_modified(now - Duration::from_secs(days * 86_400))
                    .unwrap();
            }
            let other = tmp.path.join("other.txt");
            File::create(&other)
                .unwrap()
                .set_modified(UNIX_EPOCH)
                .unwrap();
            let link = tmp.path.join("link.cast");
            std::os::unix::fs::symlink(&other, &link).unwrap();
            fs::create_dir(tmp.path.join("dir.cast")).unwrap();
            let manager = TerminalManager::new(
                tmp.path.clone(),
                TerminalConfig {
                    recordings_max_files: max_files,
                    recordings_max_age_days: max_age,
                },
            );
            let list = manager.list_recordings().unwrap();
            let names: Vec<_> = list.items.iter().map(|item| item.name.as_str()).collect();
            assert_eq!(names, expected, "files={max_files} age={max_age}");
            assert!(other.is_file());
            assert!(link.is_symlink());
            assert!(tmp.path.join("dir.cast").is_dir());
        }
    }

    #[test]
    fn recording_retention_skips_missing_dir_and_exact_age_limit() {
        let tmp = TempDirGuard::new("zaook-retention");
        let dir = tmp.path.join("missing");
        let config = TerminalConfig::default();
        let manager = TerminalManager::new(dir.clone(), config);
        assert!(manager.list_recordings().unwrap().items.is_empty());
        assert!(!dir.exists());
        let now = SystemTime::now();
        let limit = now - Duration::from_secs(30 * 86_400);
        assert!(!should_prune(config, 0, limit, now));
        assert!(should_prune(config, 0, limit - Duration::from_secs(1), now));
    }

    #[test]
    fn stopping_one_recording_never_unlinks_an_active_recording() {
        let tmp = TempDirGuard::new("zaook-retention");
        let config = TerminalConfig {
            recordings_max_files: 1,
            recordings_max_age_days: 1,
        };
        let manager = TerminalManager::new(tmp.path.clone(), config);
        let store = &manager.inner.recordings;
        let active = AsciicastRecorder::create(store, "one", 80, 24).unwrap();
        let path = tmp.path.join(&active.file_name);
        File::open(&path).unwrap().set_modified(UNIX_EPOCH).unwrap();
        let second = AsciicastRecorder::create(store, "two", 80, 24).unwrap();
        second.finish().unwrap();
        assert!(path.is_file());
        active.finish().unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn test_recording_name_validation() {
        let tmp = TempDirGuard::new("zaook-term-name");
        let manager = TerminalManager::new(tmp.path.clone(), TerminalConfig::default());

        for bad in [
            "../evil.cast",
            "a/b.cast",
            "bad.txt",
            "..cast",
            ".cast",
            "",
            "bad\0.cast",
        ] {
            let err = manager
                .read_recording(bad)
                .expect_err(&format!("expected invalid name for {bad:?}"));
            let (status, body) = error_status_and_body(err).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "name={bad:?}");
            assert!(
                body.contains("terminal_invalid_name"),
                "name={bad:?}, body={body}"
            );
        }
    }

    #[tokio::test]
    async fn test_exit_notification_and_kill() {
        let tmp = TempDirGuard::new("zaook-term-exit");
        let manager = TerminalManager::new(tmp.path.clone(), TerminalConfig::default());

        // Case 1: explicit exit 7
        let info1 = manager
            .create(CreateSessionBody {
                cwd: Some("/tmp".to_string()),
                ..Default::default()
            })
            .expect("create s1");
        let s1 = manager.get(&info1.session_id).expect("get s1");
        let mut exit_rx1 = s1.subscribe_exit();

        s1.write_input(b"exit 7\n".to_vec()).expect("write exit 7");
        let code1 = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(code) = *exit_rx1.borrow() {
                    return code;
                }
                exit_rx1.changed().await.expect("exit watch changed");
            }
        })
        .await
        .expect("timed out waiting for exit 7");
        assert_eq!(code1, 7);
        manager.close(&info1.session_id);

        // Case 2: kill via close
        let info2 = manager
            .create(CreateSessionBody {
                cwd: Some("/tmp".to_string()),
                ..Default::default()
            })
            .expect("create s2");
        let s2 = manager.get(&info2.session_id).expect("get s2");
        let mut exit_rx2 = s2.subscribe_exit();

        assert!(manager.close(&info2.session_id));
        let code2 = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(code) = *exit_rx2.borrow() {
                    return code;
                }
                exit_rx2.changed().await.expect("exit watch changed");
            }
        })
        .await
        .expect("timed out waiting for killed exit");
        let _ = code2;
    }
}
