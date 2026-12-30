use crate::compress::SpilloverStore;
use crate::config::AppConfig;
use crate::mcp::downstream::DownstreamMcpHub;
use crate::oauth::OAuthStore;
use crate::security::PathGuard;
use crate::skills::SkillRegistry;
use anyhow::Result;
use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Notify;

/// Maximum serialized UTF-8 byte length stored per request/response event payload.
pub const EVENT_PAYLOAD_MAX_BYTES: usize = 64 * 1024;
const EVENT_BUFFER_CAP: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadRecord {
    pub mtime_secs: u64,
    pub sha256: String,
    pub start_line: usize,
    pub end_line: usize,
    pub is_full_file: bool,
    #[serde(default = "Utc::now")]
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSession {
    cwd: PathBuf,
    read_files: HashMap<PathBuf, ReadRecord>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedSessionsFile {
    sessions: HashMap<String, PersistedSession>,
}

#[derive(Debug, Clone)]
pub struct UndoSnapshot {
    pub path: PathBuf,
    pub previous_content: Option<Vec<u8>>,
    pub saved_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SessionState {
    pub id: String,
    pub cwd: PathBuf,
    pub read_files: HashMap<PathBuf, ReadRecord>,
    pub undo_stack: Vec<UndoSnapshot>,
    pub created_at: DateTime<Utc>,
}

impl SessionState {
    pub fn new(id: String, cwd: PathBuf) -> Self {
        Self {
            id,
            cwd,
            read_files: HashMap::new(),
            undo_stack: Vec::new(),
            created_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Shell,
    Monitor,
    Agent,
    Mcp,
    Script,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSummary {
    pub task_id: String,
    pub kind: TaskKind,
    pub description: String,
    pub status: TaskStatus,
    pub exit_code: Option<i32>,
    pub total_lines: usize,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_event_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_event_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskFullDetail {
    pub summary: TaskSummary,
    pub output_lines: Vec<String>,
    pub output_truncated: bool,
    pub final_result: Option<String>,
}

pub struct ManagedTask {
    pub task_id: String,
    pub kind: TaskKind,
    pub description: String,
    pub status: TaskStatus,
    pub exit_code: Option<i32>,
    pub output_lines: Vec<String>,
    pub read_cursor: usize,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub final_result: Option<String>,
    pub origin_event_id: Option<u64>,
    pub completion_event_id: Option<u64>,
    pub cancel_tx: Option<tokio::sync::oneshot::Sender<()>>,
    pub notify: Arc<Notify>,
}

/// Manages background shell commands, Monitor streams, and async Agent jobs with incremental cursors.
pub struct BackgroundTaskManager {
    tasks: RwLock<HashMap<String, ManagedTask>>,
}

impl Default for BackgroundTaskManager {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundTaskManager {
    pub fn new() -> Self {
        Self {
            tasks: RwLock::new(HashMap::new()),
        }
    }

    pub fn register(
        &self,
        prefix: &str,
        kind: TaskKind,
        description: String,
        cancel_tx: tokio::sync::oneshot::Sender<()>,
    ) -> (String, Arc<Notify>) {
        let short = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let task_id = format!("{prefix}-{short}");
        let notify = Arc::new(Notify::new());
        let task = ManagedTask {
            task_id: task_id.clone(),
            kind,
            description,
            status: TaskStatus::Running,
            exit_code: None,
            output_lines: Vec::new(),
            read_cursor: 0,
            started_at: Utc::now(),
            finished_at: None,
            final_result: None,
            origin_event_id: None,
            completion_event_id: None,
            cancel_tx: Some(cancel_tx),
            notify: notify.clone(),
        };
        self.tasks.write().insert(task_id.clone(), task);
        (task_id, notify)
    }

    pub fn push_line(&self, task_id: &str, line: String) {
        let notify = {
            let mut map = self.tasks.write();
            let Some(task) = map.get_mut(task_id) else {
                return;
            };
            // Bound retained lines to prevent unbounded memory growth on runaway processes
            if task.output_lines.len() >= 20_000 {
                task.output_lines.drain(..5_000);
                task.read_cursor = task.read_cursor.saturating_sub(5_000);
            }
            task.output_lines.push(line);
            task.notify.clone()
        };
        notify.notify_waiters();
    }

    pub fn finish(
        &self,
        task_id: &str,
        status: TaskStatus,
        exit_code: Option<i32>,
        final_result: Option<String>,
    ) {
        let notify = {
            let mut map = self.tasks.write();
            let Some(task) = map.get_mut(task_id) else {
                return;
            };
            task.status = status;
            task.exit_code = exit_code;
            task.finished_at = Some(Utc::now());
            task.final_result = final_result;
            task.cancel_tx = None;
            task.notify.clone()
        };
        notify.notify_waiters();
    }

    pub fn stop(&self, task_id: &str) -> Result<String> {
        let mut map = self.tasks.write();
        let task = map
            .get_mut(task_id)
            .ok_or_else(|| anyhow::anyhow!("unknown task_id '{task_id}'"))?;
        if let Some(tx) = task.cancel_tx.take() {
            let _ = tx.send(());
        }
        task.status = TaskStatus::Stopped;
        task.finished_at = Some(Utc::now());
        task.notify.notify_waiters();
        Ok(format!("Stopped task {task_id} ({})", task.description))
    }

    /// Wait up to `wait_ms` for new output lines or completion, then drain incremental lines from `read_cursor`.
    pub async fn poll_delta(
        &self,
        task_id: &str,
        wait_ms: u64,
        max_lines: usize,
    ) -> Result<(TaskSummary, Vec<String>, Option<String>)> {
        self.poll_delta_with_options(task_id, wait_ms, max_lines, false)
            .await
    }

    /// Coalesced polling for remote MCP clients with tight per-turn tool-call limits.
    /// When `wait_for_exit` is true, waits until the task finishes OR `wait_ms` (capped at 45s) elapses,
    /// then drains accumulated lines in one shot instead of waking immediately on line 1.
    pub async fn poll_delta_with_options(
        &self,
        task_id: &str,
        wait_ms: u64,
        max_lines: usize,
        wait_for_exit: bool,
    ) -> Result<(TaskSummary, Vec<String>, Option<String>)> {
        let capped_wait = wait_ms.min(45_000);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(capped_wait);

        loop {
            let (has_new, is_done, notify) = {
                let map = self.tasks.read();
                let task = map
                    .get(task_id)
                    .ok_or_else(|| anyhow::anyhow!("unknown task_id '{task_id}'"))?;
                let has_new = task.read_cursor < task.output_lines.len();
                let is_done = task.status != TaskStatus::Running;
                (has_new, is_done, task.notify.clone())
            };

            let should_stop = if wait_for_exit {
                is_done || capped_wait == 0 || tokio::time::Instant::now() >= deadline
            } else {
                has_new || is_done || capped_wait == 0 || tokio::time::Instant::now() >= deadline
            };

            if should_stop {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let _ = tokio::time::timeout(remaining, notify.notified()).await;
        }

        let mut map = self.tasks.write();
        let task = map
            .get_mut(task_id)
            .ok_or_else(|| anyhow::anyhow!("unknown task_id '{task_id}'"))?;
        let avail = task.output_lines.len().saturating_sub(task.read_cursor);
        // When the task has already finished or wait_for_exit coalescing is active, drain all
        // available lines (subject to downstream RTK compaction/spillover) to avoid multi-call drain loops.
        let take_n = if wait_for_exit || task.status != TaskStatus::Running {
            avail
        } else {
            avail.min(max_lines.max(1))
        };
        let lines = task.output_lines[task.read_cursor..task.read_cursor + take_n].to_vec();
        task.read_cursor += take_n;

        let summary = TaskSummary {
            task_id: task.task_id.clone(),
            kind: task.kind.clone(),
            description: task.description.clone(),
            status: task.status.clone(),
            exit_code: task.exit_code,
            total_lines: task.output_lines.len(),
            started_at: task.started_at,
            finished_at: task.finished_at,
            origin_event_id: task.origin_event_id,
            completion_event_id: task.completion_event_id,
        };
        Ok((summary, lines, task.final_result.clone()))
    }

    pub fn set_origin_event_id(&self, task_id: &str, event_id: u64) {
        if let Some(task) = self.tasks.write().get_mut(task_id)
            && task.origin_event_id.is_none()
        {
            task.origin_event_id = Some(event_id);
        }
    }

    pub fn set_completion_event_id(&self, task_id: &str, event_id: u64) {
        if let Some(task) = self.tasks.write().get_mut(task_id) {
            task.completion_event_id = Some(event_id);
        }
    }

    /// Link any background tasks spawned during a `tools/call` invocation (or referenced in its
    /// output text) to that invocation's audit event ID.
    pub fn link_origin_event(&self, call_started_at: DateTime<Utc>, event_id: u64, output_text: &str) {
        let mut map = self.tasks.write();
        for task in map.values_mut() {
            if task.origin_event_id.is_none()
                && (task.started_at >= call_started_at || output_text.contains(&task.task_id))
            {
                task.origin_event_id = Some(event_id);
            }
        }
    }

    pub fn get_full_detail(&self, task_id: &str) -> Option<TaskFullDetail> {
        const MAX_DETAIL_LINES: usize = 500;
        self.tasks.read().get(task_id).map(|t| {
            let total = t.output_lines.len();
            let (output_lines, output_truncated) = if total > MAX_DETAIL_LINES {
                (t.output_lines[total - MAX_DETAIL_LINES..].to_vec(), true)
            } else {
                (t.output_lines.clone(), false)
            };
            TaskFullDetail {
                summary: TaskSummary {
                    task_id: t.task_id.clone(),
                    kind: t.kind.clone(),
                    description: t.description.clone(),
                    status: t.status.clone(),
                    exit_code: t.exit_code,
                    total_lines: total,
                    started_at: t.started_at,
                    finished_at: t.finished_at,
                    origin_event_id: t.origin_event_id,
                    completion_event_id: t.completion_event_id,
                },
                output_lines,
                output_truncated,
                final_result: t.final_result.clone(),
            }
        })
    }

    pub fn list(&self) -> Vec<TaskSummary> {
        let mut out: Vec<_> = self
            .tasks
            .read()
            .values()
            .map(|t| TaskSummary {
                task_id: t.task_id.clone(),
                kind: t.kind.clone(),
                description: t.description.clone(),
                status: t.status.clone(),
                exit_code: t.exit_code,
                total_lines: t.output_lines.len(),
                started_at: t.started_at,
                finished_at: t.finished_at,
                origin_event_id: t.origin_event_id,
                completion_event_id: t.completion_event_id,
            })
            .collect();
        out.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        out
    }

    pub fn get_summary(&self, task_id: &str) -> Option<(TaskSummary, Option<String>)> {
        self.tasks.read().get(task_id).map(|t| {
            (
                TaskSummary {
                    task_id: t.task_id.clone(),
                    kind: t.kind.clone(),
                    description: t.description.clone(),
                    status: t.status.clone(),
                    exit_code: t.exit_code,
                    total_lines: t.output_lines.len(),
                    started_at: t.started_at,
                    finished_at: t.finished_at,
                    origin_event_id: t.origin_event_id,
                    completion_event_id: t.completion_event_id,
                },
                t.final_result.clone(),
            )
        })
    }
}

const LOG_BUFFER_CAP: usize = 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub level: String,
    pub source: String,
    pub message: String,
}

#[derive(Debug, Default)]
struct LogBufferInner {
    next_seq: u64,
    entries: VecDeque<LogEntry>,
}

/// Bounded in-memory ring buffer capturing tracing events and tunnel subprocess output.
pub struct LogBuffer {
    cap: usize,
    inner: RwLock<LogBufferInner>,
}

impl LogBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            inner: RwLock::new(LogBufferInner {
                next_seq: 1,
                entries: VecDeque::with_capacity(cap.min(256)),
            }),
        }
    }

    pub fn push(&self, level: &str, source: &str, message: impl Into<String>) {
        let msg = message.into();
        let trimmed = msg.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            return;
        }
        let mut inner = self.inner.write();
        let seq = inner.next_seq;
        inner.next_seq = seq.saturating_add(1);
        if inner.entries.len() >= self.cap {
            inner.entries.pop_front();
        }
        inner.entries.push_back(LogEntry {
            seq,
            timestamp: Utc::now(),
            level: level.to_ascii_uppercase(),
            source: source.to_ascii_lowercase(),
            message: trimmed.to_string(),
        });
    }

    /// Return entries with `seq > since` up to `limit`, plus the current highest sequence number.
    pub fn query(&self, since: u64, limit: usize) -> (Vec<LogEntry>, u64) {
        let inner = self.inner.read();
        let latest_seq = inner.next_seq.saturating_sub(1);
        let cap = limit.clamp(1, self.cap);
        if since == 0 {
            let skip = inner.entries.len().saturating_sub(cap);
            let entries = inner.entries.iter().skip(skip).cloned().collect();
            return (entries, latest_seq);
        }
        let entries = inner
            .entries
            .iter()
            .filter(|e| e.seq > since)
            .take(cap)
            .cloned()
            .collect();
        (entries, latest_seq)
    }
}

pub fn global_log_buffer() -> Arc<LogBuffer> {
    static BUF: std::sync::OnceLock<Arc<LogBuffer>> = std::sync::OnceLock::new();
    BUF.get_or_init(|| Arc::new(LogBuffer::new(LOG_BUFFER_CAP)))
        .clone()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TunnelStatus {
    pub provider: String,
    pub state: String,
    pub public_url: Option<String>,
    pub mcp_url: Option<String>,
    pub auth_url: Option<String>,
    pub funnel_enable_url: Option<String>,
    pub detail: Option<String>,
    pub phase_started_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEventPayload {
    pub data: serde_json::Value,
    pub original_bytes: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuditEventDetail {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<AuditEventPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<AuditEventPayload>,
}

impl AuditEventPayload {
    pub fn from_json(value: serde_json::Value) -> Self {
        let serialized = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_string());
        let original_bytes = serialized.len();
        if original_bytes <= EVENT_PAYLOAD_MAX_BYTES {
            return Self {
                data: value,
                original_bytes,
                truncated: false,
            };
        }
        let mut end = EVENT_PAYLOAD_MAX_BYTES;
        while end > 0 && !serialized.is_char_boundary(end) {
            end -= 1;
        }
        let preview = serialized[..end].to_string();
        Self {
            data: serde_json::json!({
                "_truncated": true,
                "original_bytes": original_bytes,
                "shown_bytes": end,
                "preview": preview,
            }),
            original_bytes,
            truncated: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: u64,
    pub timestamp: DateTime<Utc>,
    pub kind: String,
    pub summary: String,
    pub client_ua: Option<String>,
    pub latency_ms: Option<u64>,
    pub is_error: bool,
    pub has_detail: bool,
}

#[derive(Debug, Clone)]
pub struct StoredAuditEvent {
    pub summary: AuditEvent,
    pub detail: Option<AuditEventDetail>,
}

#[derive(Debug, Clone)]
pub struct CallBudgetState {
    pub count: usize,
    pub last_call: std::time::Instant,
}

pub struct AppState {
    pub data_dir: PathBuf,
    pub default_cwd: PathBuf,
    pub config: RwLock<AppConfig>,
    pub guard: RwLock<PathGuard>,
    pub oauth: Arc<OAuthStore>,
    pub spillovers: Arc<SpilloverStore>,
    pub skills: RwLock<SkillRegistry>,
    pub downstream: Arc<DownstreamMcpHub>,
    pub lsp: Arc<crate::lsp::LspManager>,
    pub sessions: RwLock<HashMap<String, SessionState>>,
    pub bg_tasks: Arc<BackgroundTaskManager>,
    pub tunnel_status: RwLock<TunnelStatus>,
    pub events: RwLock<VecDeque<StoredAuditEvent>>,
    next_event_id: AtomicU64,
    call_budgets: RwLock<HashMap<String, CallBudgetState>>,
    pub logs: Arc<LogBuffer>,
    pub update_job: Arc<RwLock<Option<crate::update::UpdateJobStatus>>>,
    pub restart_requested: Arc<std::sync::atomic::AtomicBool>,
    pub restart_notify: Arc<tokio::sync::Notify>,
    pub started_at: DateTime<Utc>,
}

impl AppState {
    pub fn build(data_dir: PathBuf, config: AppConfig) -> Result<Arc<Self>> {
        Self::build_with_cwd(data_dir, config, AppConfig::default_session_cwd())
    }

    pub fn build_with_cwd(
        data_dir: PathBuf,
        config: AppConfig,
        default_cwd: PathBuf,
    ) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&data_dir)?;
        let default_cwd = dunce::canonicalize(&default_cwd).unwrap_or(default_cwd);
        let oauth = Arc::new(OAuthStore::load_or_init(&data_dir)?);
        let spillovers = Arc::new(SpilloverStore::new(&data_dir)?);
        let skills = SkillRegistry::discover_global(&config.skills);
        let downstream = Arc::new(DownstreamMcpHub::from_config(
            &config.downstream_mcp,
            &data_dir,
        ));
        let guard = PathGuard::with_allowed_paths(
            &data_dir,
            config.security.block_destructive_shell,
            &config.security.allowed_paths,
        );
        let initial_cwd = if guard.is_restricted() && !guard.is_path_allowed(&default_cwd) {
            guard
                .allowed_paths()
                .iter()
                .find(|p| p.is_dir())
                .cloned()
                .unwrap_or_else(|| default_cwd.clone())
        } else {
            default_cwd.clone()
        };

        let mut sessions = HashMap::new();
        sessions.insert(
            "default".to_string(),
            SessionState::new("default".to_string(), initial_cwd.clone()),
        );
        // Restore persisted OAuth client-scoped sessions (`client:*`) so CWD and read_files survive
        // both Gemini Web worker session rotations and `laca` restarts.
        for (sid, saved) in load_persisted_sessions(&data_dir) {
            let effective_cwd = if saved.cwd.is_dir() && guard.is_path_allowed(&saved.cwd) {
                saved.cwd
            } else {
                initial_cwd.clone()
            };
            let mut st = SessionState::new(sid.clone(), effective_cwd);
            st.read_files = saved.read_files;
            sessions.insert(sid, st);
        }

        let initial_tunnel = TunnelStatus {
            provider: config.tunnel.provider.clone(),
            state: "idle".to_string(),
            public_url: config.server.public_base_url.clone(),
            mcp_url: config
                .server
                .public_base_url
                .as_ref()
                .map(|u| format!("{}/mcp", u.trim_end_matches('/'))),
            ..Default::default()
        };

        let lsp = Arc::new(crate::lsp::LspManager::new());

        let state = Arc::new(Self {
            data_dir,
            default_cwd,
            config: RwLock::new(config),
            guard: RwLock::new(guard),
            oauth,
            spillovers,
            skills: RwLock::new(skills),
            downstream,
            lsp,
            sessions: RwLock::new(sessions),
            bg_tasks: Arc::new(BackgroundTaskManager::new()),
            tunnel_status: RwLock::new(initial_tunnel),
            events: RwLock::new(VecDeque::with_capacity(EVENT_BUFFER_CAP)),
            next_event_id: AtomicU64::new(1),
            call_budgets: RwLock::new(HashMap::new()),
            logs: global_log_buffer(),
            started_at: Utc::now(),
            update_job: Arc::new(RwLock::new(None)),
            restart_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            restart_notify: Arc::new(tokio::sync::Notify::new()),
        });

        // Background LSP idle-reaper task (runs only if a Tokio runtime is active)
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let weak_state = Arc::downgrade(&state);
            handle.spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                ticker.tick().await;
                loop {
                    ticker.tick().await;
                    let Some(st) = weak_state.upgrade() else {
                        break;
                    };
                    let idle_secs = st.config.read().lsp.idle_timeout_secs;
                    st.lsp.reap_idle(idle_secs).await;
                }
            });
        }

        Ok(state)
    }

    /// Increment the rolling per-client web prompt tool-call counter (disabled on `stdio-*`
    /// or when `server.estimated_web_call_limit == 0`). Resets automatically after
    /// `server.budget_idle_reset_secs` of inactivity between user prompts.
    pub fn record_web_tool_call(&self, session_id: &str) -> Option<usize> {
        if session_id.starts_with("stdio-") {
            return None;
        }
        let (limit, reset_secs) = {
            let cfg = self.config.read();
            (
                cfg.server.estimated_web_call_limit,
                cfg.server.budget_idle_reset_secs.max(10),
            )
        };
        if limit == 0 {
            return None;
        }
        let now = std::time::Instant::now();
        let mut map = self.call_budgets.write();
        let entry = map
            .entry(session_id.to_string())
            .or_insert(CallBudgetState {
                count: 0,
                last_call: now,
            });
        if now.duration_since(entry.last_call) >= std::time::Duration::from_secs(reset_secs) {
            entry.count = 0;
        }
        entry.count += 1;
        entry.last_call = now;
        Some(entry.count)
    }

    /// Read the active non-expired rolling web prompt tool-call count for `session_id`.
    pub fn current_web_tool_call_count(&self, session_id: &str) -> usize {
        if session_id.starts_with("stdio-") {
            return 0;
        }
        let (limit, reset_secs) = {
            let cfg = self.config.read();
            (
                cfg.server.estimated_web_call_limit,
                cfg.server.budget_idle_reset_secs.max(10),
            )
        };
        if limit == 0 {
            return 0;
        }
        let map = self.call_budgets.read();
        let Some(entry) = map.get(session_id) else {
            return 0;
        };
        if entry.last_call.elapsed() >= std::time::Duration::from_secs(reset_secs) {
            return 0;
        }
        entry.count
    }

    /// Record a background-promoted task completion/failure event in the dashboard Events tab
    /// and optionally fire a non-blocking native OS desktop notification.
    pub fn notify_background_task_completion(
        &self,
        task_id: &str,
        kind_label: &str,
        description: &str,
        succeeded: bool,
        result_preview: &str,
    ) {
        let kind = if succeeded {
            "task.completed"
        } else {
            "task.failed"
        };
        let status_word = if succeeded { "completed" } else { "failed" };
        let short_desc: String = description.chars().take(100).collect();
        let completion_ev_id = self.record_event_with_detail(
            kind,
            format!("{kind_label} {task_id} {status_word}: {short_desc}"),
            None,
            None,
            !succeeded,
            Some(AuditEventDetail {
                method: Some(format!("background.{kind_label}")),
                tool_name: Some(kind_label.to_string()),
                session_id: None,
                request: Some(AuditEventPayload::from_json(serde_json::json!({
                    "task_id": task_id,
                    "description": description,
                }))),
                response: Some(AuditEventPayload::from_json(serde_json::json!({
                    "status": status_word,
                    "preview": result_preview.chars().take(4_000).collect::<String>(),
                }))),
            }),
        );
        self.bg_tasks
            .set_completion_event_id(task_id, completion_ev_id);

        let should_notify = self.config.read().agent.notify_on_complete
            && std::env::var("LACA_NO_DESKTOP_NOTIFY").is_err();
        if !should_notify {
            return;
        }
        let title = format!("LACA {kind_label} {status_word}");
        let body = format!("{task_id}: {short_desc}");
        spawn_os_desktop_notification(title, body);
    }

    pub fn snap_cwd_to_allowed(&self, cwd: PathBuf) -> PathBuf {
        let guard = self.guard.read();
        if !guard.is_restricted() || guard.is_path_allowed(&cwd) {
            return cwd;
        }
        guard
            .allowed_paths()
            .iter()
            .find(|p| p.is_dir())
            .cloned()
            .unwrap_or(cwd)
    }

    pub fn snap_all_sessions_to_allowed(&self) {
        let guard = self.guard.read();
        if !guard.is_restricted() {
            return;
        }
        let Some(fallback) = guard.allowed_paths().iter().find(|p| p.is_dir()).cloned() else {
            return;
        };
        let mut changed_persisted = false;
        {
            let mut map = self.sessions.write();
            for (sid, s) in map.iter_mut() {
                if !guard.is_path_allowed(&s.cwd) {
                    s.cwd = fallback.clone();
                    if should_persist_session(sid) {
                        changed_persisted = true;
                    }
                }
            }
        }
        drop(guard);
        if changed_persisted {
            self.persist_sessions();
        }
    }

    pub fn ensure_session(&self, session_id: &str) -> PathBuf {
        let mut map = self.sessions.write();
        if let Some(s) = map.get(session_id) {
            return self.snap_cwd_to_allowed(s.cwd.clone());
        }
        let default_cwd = self.snap_cwd_to_allowed(self.default_cwd.clone());
        map.insert(
            session_id.to_string(),
            SessionState::new(session_id.to_string(), default_cwd.clone()),
        );
        default_cwd
    }

    pub fn session_cwd(&self, session_id: &str) -> PathBuf {
        let raw = self
            .sessions
            .read()
            .get(session_id)
            .map(|s| s.cwd.clone())
            .unwrap_or_else(|| self.default_cwd.clone());
        self.snap_cwd_to_allowed(raw)
    }

    pub fn set_session_cwd(&self, session_id: &str, new_cwd: PathBuf) {
        {
            let mut map = self.sessions.write();
            let entry = map
                .entry(session_id.to_string())
                .or_insert_with(|| SessionState::new(session_id.to_string(), new_cwd.clone()));
            entry.cwd = new_cwd;
        }
        if should_persist_session(session_id) {
            self.persist_sessions();
        }
    }

    pub fn record_read(&self, session_id: &str, path: PathBuf, mut rec: ReadRecord) {
        rec.recorded_at = Utc::now();
        {
            let default_cwd = self.default_cwd.clone();
            let mut map = self.sessions.write();
            let entry = map
                .entry(session_id.to_string())
                .or_insert_with(|| SessionState::new(session_id.to_string(), default_cwd));
            entry.read_files.insert(path, rec);
            // Keep persisted read cache bounded at 500 most-recent entries per client.
            if entry.read_files.len() > 500 {
                let mut pairs: Vec<(PathBuf, DateTime<Utc>)> = entry
                    .read_files
                    .iter()
                    .map(|(k, v)| (k.clone(), v.recorded_at))
                    .collect();
                pairs.sort_by_key(|(_, ts)| *ts);
                let drop_n = entry.read_files.len().saturating_sub(450);
                for (old_k, _) in pairs.into_iter().take(drop_n) {
                    entry.read_files.remove(&old_k);
                }
            }
        }
        if should_persist_session(session_id) {
            self.persist_sessions();
        }
    }

    fn persist_sessions(&self) {
        let mut out = PersistedSessionsFile::default();
        {
            let map = self.sessions.read();
            for (sid, s) in map.iter() {
                if !should_persist_session(sid) {
                    continue;
                }
                out.sessions.insert(
                    sid.clone(),
                    PersistedSession {
                        cwd: s.cwd.clone(),
                        read_files: s.read_files.clone(),
                        updated_at: Utc::now(),
                    },
                );
            }
        }
        if let Ok(json) = serde_json::to_string_pretty(&out) {
            let path = sessions_state_path(&self.data_dir);
            let tmp = self
                .data_dir
                .join(format!("sessions_state.tmp.{}", uuid::Uuid::new_v4().simple()));
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    pub fn get_read_record(&self, session_id: &str, path: &Path) -> Option<ReadRecord> {
        self.sessions
            .read()
            .get(session_id)
            .and_then(|s| s.read_files.get(path).cloned())
    }

    pub fn push_undo(&self, session_id: &str, snap: UndoSnapshot) {
        let default_cwd = self.default_cwd.clone();
        let mut map = self.sessions.write();
        let entry = map
            .entry(session_id.to_string())
            .or_insert_with(|| SessionState::new(session_id.to_string(), default_cwd));
        if entry.undo_stack.len() >= 50 {
            entry.undo_stack.remove(0);
        }
        entry.undo_stack.push(snap);
    }

    pub fn pop_undo(&self, session_id: &str) -> Option<UndoSnapshot> {
        self.sessions
            .write()
            .get_mut(session_id)
            .and_then(|s| s.undo_stack.pop())
    }

    /// Return global skills merged with any project-local skills discovered from the session's active CWD.
    pub fn skills_for_session(&self, session_id: &str) -> SkillRegistry {
        let cwd = self.session_cwd(session_id);
        let cfg = self.config.read().skills.clone();
        self.skills.read().with_project_cwd(&cwd, &cfg)
    }

    pub fn active_session_cwds(&self) -> Vec<String> {
        let mut cwds: Vec<String> = self
            .sessions
            .read()
            .values()
            .map(|s| s.cwd.display().to_string())
            .collect();
        cwds.sort();
        cwds.dedup();
        cwds
    }

    pub fn refresh_skills_and_guard(&self) {
        let cfg = self.config.read().clone();
        let skills = SkillRegistry::discover_global(&cfg.skills);
        *self.guard.write() = PathGuard::new(&self.data_dir, cfg.security.block_destructive_shell);
        *self.skills.write() = skills;
    }

    pub fn record_event(
        &self,
        kind: &str,
        summary: impl Into<String>,
        client_ua: Option<String>,
        latency_ms: Option<u64>,
        is_error: bool,
    ) {
        self.record_event_with_detail(kind, summary, client_ua, latency_ms, is_error, None);
    }

    pub fn record_event_with_detail(
        &self,
        kind: &str,
        summary: impl Into<String>,
        client_ua: Option<String>,
        latency_ms: Option<u64>,
        is_error: bool,
        detail: Option<AuditEventDetail>,
    ) -> u64 {
        let id = self.next_event_id.fetch_add(1, Ordering::Relaxed);
        let has_detail = detail.is_some();
        let entry = StoredAuditEvent {
            summary: AuditEvent {
                id,
                timestamp: Utc::now(),
                kind: kind.to_string(),
                summary: summary.into(),
                client_ua,
                latency_ms,
                is_error,
                has_detail,
            },
            detail,
        };
        let mut ev = self.events.write();
        if ev.len() >= EVENT_BUFFER_CAP {
            ev.pop_front();
        }
        ev.push_back(entry);
        id
    }

    pub fn recent_events(&self) -> Vec<AuditEvent> {
        self.events.read().iter().rev().map(|e| e.summary.clone()).collect()
    }

    pub fn event_detail(&self, id: u64) -> Option<(AuditEvent, Option<AuditEventDetail>)> {
        self.events
            .read()
            .iter()
            .rev()
            .find(|e| e.summary.id == id)
            .map(|e| (e.summary.clone(), e.detail.clone()))
    }

    pub fn log(&self, level: &str, source: &str, message: impl Into<String>) {
        self.logs.push(level, source, message);
    }

    pub fn effective_origin(&self, fallback_host: Option<&str>) -> String {
        if let Some(ref pub_url) = self.tunnel_status.read().public_url {
            return pub_url.trim_end_matches('/').to_string();
        }
        if let Some(ref pub_url) = self.config.read().server.public_base_url {
            return pub_url.trim_end_matches('/').to_string();
        }
        if let Some(host) = fallback_host {
            let scheme = if host.starts_with("127.0.0.1") || host.starts_with("localhost") {
                "http"
            } else {
                "https"
            };
            return format!("{scheme}://{host}");
        }
        let s = &self.config.read().server;
        format!("http://{}:{}", s.host, s.port)
    }
}

fn should_persist_session(session_id: &str) -> bool {
    session_id.starts_with("client:")
}

fn sessions_state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("sessions_state.json")
}

fn load_persisted_sessions(data_dir: &Path) -> HashMap<String, PersistedSession> {
    let path = sessions_state_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    serde_json::from_str::<PersistedSessionsFile>(&raw)
        .map(|f| f.sessions)
        .unwrap_or_default()
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn build_windows_toast_args(title: &str, body: &str) -> Vec<String> {
    let t = xml_escape(title);
    let b = xml_escape(body);
    let script = format!(
        "$ErrorActionPreference='SilentlyContinue'; \
         [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; \
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null; \
         $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
         $xml.LoadXml('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">{t}</text><text id=\"2\">{b}</text></binding></visual></toast>'); \
         $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('LACA MCP').Show($toast);"
    );
    // Never pass `-WindowStyle Hidden`: on Windows, PowerShell calls ShowWindow(GetConsoleWindow(), SW_HIDE)
    // which would hide the parent cmd.exe window if any console were inherited. Use CREATE_NO_WINDOW instead.
    vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-Command".to_string(),
        script,
    ]
}

/// Best-effort non-blocking native OS notification when a background-promoted continuous task ends.
fn spawn_os_desktop_notification(title: String, body: String) {
    if cfg!(test) {
        return;
    }
    std::thread::spawn(move || {
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let args = build_windows_toast_args(&title, &body);
            let _ = std::process::Command::new("powershell")
                .args(&args)
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        #[cfg(target_os = "macos")]
        {
            let t = title.replace('"', "\\\"");
            let b = body.replace('"', "\\\"");
            let _ = std::process::Command::new("osascript")
                .args([
                    "-e",
                    &format!("display notification \"{b}\" with title \"{t}\""),
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let _ = std::process::Command::new("notify-send")
                .args([&title, &body])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_buffer_evicts_oldest_and_tracks_monotonic_seq() {
        let buf = LogBuffer::new(3);
        buf.push("info", "server", "first");
        buf.push("warn", "tunnel", "second");
        buf.push("error", "tunnel", "third");
        buf.push("info", "server", "fourth\n");

        let (all, latest) = buf.query(0, 10);
        assert_eq!(latest, 4);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].seq, 2);
        assert_eq!(all[0].level, "WARN");
        assert_eq!(all[0].source, "tunnel");
        assert_eq!(all[2].seq, 4);
        assert_eq!(all[2].message, "fourth");

        let (since_two, latest2) = buf.query(2, 10);
        assert_eq!(latest2, 4);
        assert_eq!(since_two.len(), 2);
        assert_eq!(since_two[0].seq, 3);
        assert_eq!(since_two[1].seq, 4);
    }

    #[test]
    fn log_buffer_ignores_empty_messages() {
        let buf = LogBuffer::new(5);
        buf.push("info", "server", "");
        buf.push("info", "server", "\r\n");
        let (entries, latest) = buf.query(0, 10);
        assert!(entries.is_empty());
        assert_eq!(latest, 0);
    }

    #[test]
    fn event_payload_truncates_utf8_safely_at_64kb() {
        let big = "é".repeat(40_000); // 80 KB in UTF-8
        let payload = AuditEventPayload::from_json(serde_json::json!({ "text": big }));
        assert!(payload.truncated);
        assert!(payload.original_bytes > EVENT_PAYLOAD_MAX_BYTES);
        assert_eq!(payload.data["_truncated"], true);
        assert!(
            payload.data["preview"]
                .as_str()
                .unwrap()
                .len()
                <= EVENT_PAYLOAD_MAX_BYTES
        );

        let small = AuditEventPayload::from_json(serde_json::json!({ "ok": true }));
        assert!(!small.truncated);
        assert_eq!(small.data, serde_json::json!({ "ok": true }));
    }

    #[test]
    fn event_detail_lazy_lookup_and_ring_eviction() {
        let tmp = tempfile::tempdir().unwrap();
        let state = AppState::build(tmp.path().to_path_buf(), AppConfig::default()).unwrap();
        let first_id = state.record_event_with_detail(
            "mcp.tools/call",
            "Read ok",
            None,
            Some(12),
            false,
            Some(AuditEventDetail {
                method: Some("tools/call".into()),
                tool_name: Some("Read".into()),
                session_id: Some("s1".into()),
                request: Some(AuditEventPayload::from_json(serde_json::json!({"path": "a.rs"}))),
                response: Some(AuditEventPayload::from_json(serde_json::json!({"text": "fn main() {}"}))),
            }),
        );
        for i in 0..EVENT_BUFFER_CAP {
            state.record_event("test", format!("evt {i}"), None, None, false);
        }
        assert!(state.event_detail(first_id).is_none(), "evicted event must return None");
        let last = state.recent_events()[0].clone();
        assert!(!last.has_detail);
        assert_eq!(state.recent_events().len(), EVENT_BUFFER_CAP);
    }

    #[test]
    fn web_call_budget_tracks_http_and_skips_stdio() {
        let tmp = tempfile::tempdir().unwrap();
        let state = AppState::build(tmp.path().to_path_buf(), AppConfig::default()).unwrap();
        assert_eq!(state.record_web_tool_call("stdio-abc"), None);
        assert_eq!(state.current_web_tool_call_count("stdio-abc"), 0);

        assert_eq!(state.record_web_tool_call("client:gem"), Some(1));
        assert_eq!(state.record_web_tool_call("client:gem"), Some(2));
        assert_eq!(state.current_web_tool_call_count("client:gem"), 2);
        assert_eq!(xml_escape("a<b>&\"c'"), "a&lt;b&gt;&amp;&quot;c&apos;");

        let toast_args = build_windows_toast_args("LACA Agent completed", "agent-123: done");
        assert!(
            !toast_args
                .iter()
                .any(|a| a.eq_ignore_ascii_case("-WindowStyle") || a.eq_ignore_ascii_case("Hidden")),
            "toast args must never pass -WindowStyle Hidden (would SW_HIDE parent cmd.exe)"
        );
    }
}
