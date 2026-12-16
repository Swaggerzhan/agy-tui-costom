//! 应用核心状态机：整合 ACP 异步事件、键盘/鼠标交互、斜杠命令与用户偏好持久化。

mod acp_pool;
mod commands;
mod demo;
mod elicitation;
mod events;
mod keyboard;
mod mouse;
mod mouse_overlay;
mod picker;
mod queue;
mod session_slot;
mod sessions;
#[cfg(test)]
mod sessions_tests;
mod wechat;
mod wechat_commands;
mod wechat_sessions;
#[cfg(test)]
mod wechat_tests;
mod worker_batch;
mod worker_events;
mod worker_lifecycle;
mod worker_reply;
mod workers;
#[cfg(test)]
mod workers_orchestration_tests;
#[cfg(test)]
mod workers_tests;

pub use acp_pool::WorkerManager;
pub use elicitation::ElicitationState;
pub use queue::{InFlightPrompt, QueuedMessage, QueuedMode};
pub use session_slot::{
    SessionLiveStatus, SessionSlot, SidebarSessionItem, SidebarWorkerItem, WorkerMeta,
};
pub use wechat::{WechatLoginOverlay, WechatRuntime};

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::acp::{
    AcpClient, ConfigOption, ModeInfo, PermissionRequest, SessionSummary, SlashCommandInfo,
};
use crate::background::BackgroundTracker;
use crate::clipboard::LoadedImage;
use crate::completion::{CompletionCache, CompletionMenu};
use crate::input::InputEditor;
use crate::paste::WindowsPasteState;
use crate::theme::{self, ThemePreset};
use crate::transcript::Transcript;
use crate::ui::overlay::PickerState;
use crate::ui::rows::{MdCache, ToolLabelStyle};
use crate::ui::{FrameHits, HoverTarget, TextSelection, ViewState};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPrefs {
    #[serde(default = "default_theme_id")]
    pub theme: String,
    #[serde(default = "default_true")]
    pub paint_bg: bool,
    #[serde(default = "default_true")]
    pub show_sidebar: bool,
    #[serde(default)]
    pub queued_mode: QueuedMode,
    #[serde(default)]
    pub tool_labels: ToolLabelStyle,
    /// 是否将思考块默认收起为单行（默认 `false`，即展示末尾 3 行预览）
    #[serde(default)]
    pub thought_compact: bool,
    /// 是否将待办清单（Todos）默认收起为单行（默认 `true`）
    #[serde(default = "default_true")]
    pub todos_compact: bool,
    /// 持久化的模型思考等级偏好（如 `low` / `medium` / `high` / `xhigh`，新建/恢复会话及切换模型后自动恢复）
    #[serde(default)]
    pub thought_level: Option<String>,
    #[serde(default)]
    pub wechat_enabled: bool,
    /// 侧边栏 MCP 区块是否折叠（默认 `false`，即展开）
    #[serde(default)]
    pub sidebar_mcp_collapsed: bool,
    /// 侧边栏 Skills 区块是否折叠（默认 `false`，即展开）
    #[serde(default)]
    pub sidebar_skills_collapsed: bool,
}

fn default_theme_id() -> String {
    ThemePreset::MiyuLavender.id().to_string()
}

fn default_true() -> bool {
    true
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            theme: default_theme_id(),
            paint_bg: true,
            show_sidebar: true,
            queued_mode: QueuedMode::default(),
            tool_labels: ToolLabelStyle::default(),
            thought_compact: false,
            todos_compact: true,
            thought_level: None,
            wechat_enabled: false,
            sidebar_mcp_collapsed: false,
            sidebar_skills_collapsed: false,
        }
    }
}

impl UserPrefs {
    /// 读取用户偏好配置，缺失时依次兼容迁移旧版配置路径。
    ///
    /// 返回:
    /// - 读取并解析成功返回对应 `UserPrefs`，否则返回默认偏好
    pub fn load() -> Self {
        // 1. 优先读取独立配置路径（$XDG_CONFIG_HOME/agy-tui/prefs.json 或 %APPDATA%\agy-tui\prefs.json）
        if let Some(p) = crate::paths::prefs_path()
            && let Ok(s) = std::fs::read_to_string(&p)
            && let Ok(prefs) = serde_json::from_str::<Self>(&s)
        {
            return prefs;
        }
        // 2. 依次兼容读取旧版 litemiyu-acp 配置，并自动落盘迁移到新配置路径
        for legacy in crate::paths::legacy_prefs_paths() {
            if let Ok(s) = std::fs::read_to_string(&legacy)
                && let Ok(prefs) = serde_json::from_str::<Self>(&s)
            {
                prefs.save();
                return prefs;
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        if cfg!(test) {
            return;
        }
        if let Some(p) = crate::paths::prefs_path() {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let _ = std::fs::write(p, json);
            }
        }
    }
}

const LOCAL_COMMANDS_ZH: &[(&str, &str)] = &[
    ("model", "切换模型"),
    ("effort", "切换思考等级 (low/medium/high/xhigh)"),
    ("mode", "切换执行模式 (default/accept-edits/plan)"),
    ("usage", "立即刷新 5h / 7d 账号配额用量"),
    ("queue", "切换排队等待 / 即时插话模式或管理待发队列"),
    ("session", "浏览并恢复历史会话"),
    ("new", "开启新会话"),
    ("clear", "清空并开启新会话"),
    ("image", "粘贴剪贴板图片或附加本地图片路径 (/image [路径])"),
    ("theme", "切换配色主题（支持 /theme reload | export [名] | dir）"),
    ("tools", "切换界面与工具语言风格 (en 英文 / zh 中文)"),
    ("thought", "配置思考展示形态 (compact 单行收起 / preview 3行预览 / expanded 展开)"),
    ("todos", "切换待办 Todos 默认单行收起或展开 (compact / expand / toggle)"),
    ("wechat", "配置微信接入（扫码登录 / 开关守护 / 查看状态）"),
    ("bg", "切换铺底色 / 透明继承终端背景"),
    ("sidebar", "显示 / 隐藏右侧边栏 (Ctrl+B)"),
    ("todo", "展开 / 收起待办清单 (Ctrl+T，同 /todos)"),
    ("copy", "复制回答原文（/copy [n|all]）；或鼠标直接拖拽划词自动复制"),
    ("mouse", "开关鼠标捕获（关闭后可直接终端划词）"),
    ("help", "查看快捷键与命令帮助"),
    ("quit", "退出 agy-tui"),
];

const LOCAL_COMMANDS_EN: &[(&str, &str)] = &[
    ("model", "Switch model"),
    ("effort", "Switch reasoning effort (low/medium/high/xhigh)"),
    ("mode", "Switch execution mode (default/accept-edits/plan)"),
    ("usage", "Refresh 5h / 7d account quota usage now"),
    ("queue", "Switch queue / steer mode or manage queued messages"),
    ("session", "Browse, switch, or delete sessions"),
    ("new", "Start a new session"),
    ("clear", "Clear and start a new session"),
    ("image", "Paste clipboard image or attach file (/image [path])"),
    ("theme", "Switch color theme (/theme reload | export [name] | dir)"),
    ("tools", "Switch UI & tool label language (en / zh)"),
    ("thought", "Configure thought display (compact / preview / expanded)"),
    ("todos", "Toggle default Todos display (compact / expand / toggle)"),
    ("wechat", "Configure WeChat bridge (login / toggle / status)"),
    ("bg", "Toggle theme background fill / transparent terminal"),
    ("sidebar", "Toggle right sidebar (Ctrl+B)"),
    ("todo", "Toggle docked Todos bar (Ctrl+T, alias /todos)"),
    ("copy", "Copy assistant reply (/copy [n|all]) or drag-select"),
    ("mouse", "Toggle mouse capture (off for native terminal selection)"),
    ("help", "Show keybindings and command help"),
    ("quit", "Quit agy-tui"),
];

pub(super) fn local_commands(style: ToolLabelStyle) -> &'static [(&'static str, &'static str)] {
    if style.is_en() {
        LOCAL_COMMANDS_EN
    } else {
        LOCAL_COMMANDS_ZH
    }
}

#[derive(Debug, Clone)]
pub struct PendingImage {
    pub label: String,
    pub image: LoadedImage,
}

pub struct App {
    pub client: Option<AcpClient>,
    /// 当前前台会话所绑定的 ACP 后端编号（`0` 为宿主默认后端，`>0` 为 Worker 独立后端）
    pub active_backend_id: u64,
    /// 当前前台若正在查看 Worker 会话则携带其编排元数据
    pub active_worker: Option<WorkerMeta>,
    /// 多 ACP Worker 运行时管理器（独立后端池、控制通道环境与 `--wait` 等待者）
    pub workers: WorkerManager,
    pub transcript: Transcript,
    pub editor: InputEditor,
    pub cwd: String,
    git_branch_cache: Option<(String, Instant, Option<String>)>,
    pub agent_banner: String,
    pub config_options: Vec<ConfigOption>,
    pub modes: Vec<ModeInfo>,
    pub current_mode: String,
    pub fallback_model_name: String,
    pub tier: Option<String>,
    pub available_commands: Vec<SlashCommandInfo>,
    pub recent_sessions: Vec<SessionSummary>,
    /// 本进程内已手动删除的会话 ID（防止后端短时缓存回填导致列表闪回）
    pub deleted_sessions: HashSet<String>,
    /// 后台并行存活的会话槽位表（按 ACP `session_id` 索引，支持零延迟无缝切换）
    pub parallel_sessions: HashMap<String, SessionSlot>,
    pub pending_resume: Option<String>,
    pub background: BackgroundTracker,
    pub subagents: crate::subagent::Tracker,
    pub quota: crate::quota::QuotaTracker,
    pub capabilities: crate::capabilities::CapabilitiesCache,
    /// 侧边栏 MCP 区块是否折叠（持久化偏好，默认 `false` 展开）
    pub sidebar_mcp_collapsed: bool,
    /// 侧边栏 Skills 区块是否折叠（持久化偏好，默认 `false` 展开）
    pub sidebar_skills_collapsed: bool,
    pub todo_call_ids: HashSet<String>,
    pub todo_bar_expanded: bool,
    /// 思考块默认是否收起为单行（持久化偏好）
    pub thought_compact: bool,
    /// 待办 Todos 默认是否收起为单行（持久化偏好，默认 `true`）
    pub todos_compact: bool,
    /// 持久化的模型思考等级偏好（重启/新建/恢复会话及切换模型后自动同步至后端）
    pub preferred_thought_level: Option<String>,
    /// 已自动尝试同步思考等级的 `(session_id, model_value)` 键，防止同一会话+模型循环下发
    pub last_auto_applied_thought: Option<(String, String)>,
    pub busy: bool,
    pub queued_mode: QueuedMode,
    pub queued_messages: VecDeque<QueuedMessage>,
    pub in_flight_prompts: Vec<InFlightPrompt>,
    pub next_prompt_id: u64,
    pub async_turn_last_event: Option<Instant>,
    pub async_turn_saw_usage: bool,
    pub(super) pending_compact_summary: Option<queue::PendingCompactSummary>,
    pub connecting: bool,
    pub scroll: usize,
    pub sidebar_scroll: usize,
    pub auto_follow: bool,
    pub show_sidebar: bool,
    pub tool_labels: ToolLabelStyle,
    pub mouse_capture: bool,
    pub mouse_toggle_pending: Option<bool>,
    pub external_editor_pending: bool,
    pub all_expanded: bool,
    pub tick: usize,
    pub started_at: Instant,
    pub toast: Option<(String, bool, Instant)>,
    pub completion_cache: CompletionCache,
    pub completion_selected: usize,
    pub completion_dismissed_text: Option<String>,
    pub pending_images: Vec<PendingImage>,
    pub image_seq: usize,
    pub windows_paste: WindowsPasteState,
    pub selection: Option<TextSelection>,
    pub hover: HoverTarget,
    pub dragging: bool,
    pub dragging_scrollbar: bool,
    pub picker: Option<PickerState>,
    pub theme_preview_origin: Option<(String, bool)>,
    pub permission: Option<(PermissionRequest, usize)>,
    pub elicitation: Option<ElicitationState>,
    pub wechat: WechatRuntime,
    pub last_ctrl_c: Option<Instant>,
    pub leader_pending: Option<Instant>,
    pub should_quit: bool,
    pub md_cache: MdCache,
    pub last_hits: FrameHits,
}

impl App {
    pub fn new(
        client: Option<AcpClient>,
        cwd: String,
        pending_resume: Option<String>,
        show_sidebar: bool,
        demo: bool,
    ) -> Self {
        let mut app = Self {
            client,
            active_backend_id: 0,
            active_worker: None,
            workers: WorkerManager::default(),
            transcript: Transcript::new(),
            editor: InputEditor::new(),
            cwd,
            git_branch_cache: None,
            agent_banner: if demo {
                "Demo 预览模式（内置样例）".into()
            } else {
                "等待握手…".into()
            },
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: "default".into(),
            fallback_model_name: if demo {
                "Gemini 4 Neon".into()
            } else {
                String::new()
            },
            tier: None,
            available_commands: Vec::new(),
            recent_sessions: Vec::new(),
            deleted_sessions: HashSet::new(),
            parallel_sessions: HashMap::new(),
            pending_resume,
            background: BackgroundTracker::default(),
            subagents: Default::default(),
            quota: crate::quota::QuotaTracker::new(),
            capabilities: crate::capabilities::CapabilitiesCache::new(),
            sidebar_mcp_collapsed: false,
            sidebar_skills_collapsed: false,
            todo_call_ids: HashSet::new(),
            todo_bar_expanded: false,
            thought_compact: false,
            todos_compact: true,
            preferred_thought_level: None,
            last_auto_applied_thought: None,
            busy: false,
            queued_mode: QueuedMode::default(),
            queued_messages: VecDeque::new(),
            in_flight_prompts: Vec::new(),
            next_prompt_id: 1,
            async_turn_last_event: None,
            async_turn_saw_usage: false,
            pending_compact_summary: None,
            connecting: !demo,
            scroll: 0,
            sidebar_scroll: 0,
            auto_follow: true,
            show_sidebar,
            tool_labels: ToolLabelStyle::default(),
            mouse_capture: true,
            mouse_toggle_pending: None,
            external_editor_pending: false,
            all_expanded: false,
            tick: 0,
            started_at: Instant::now(),
            toast: None,
            completion_cache: CompletionCache::default(),
            completion_selected: 0,
            completion_dismissed_text: None,
            pending_images: Vec::new(),
            image_seq: 0,
            windows_paste: WindowsPasteState::default(),
            selection: None,
            hover: HoverTarget::None,
            dragging: false,
            dragging_scrollbar: false,
            picker: None,
            theme_preview_origin: None,
            permission: None,
            elicitation: None,
            wechat: WechatRuntime::default(),
            last_ctrl_c: None,
            leader_pending: None,
            should_quit: false,
            md_cache: MdCache::new(),
            last_hits: FrameHits::default(),
        };
        if demo {
            app.load_demo_content();
        }
        app
    }

    pub(super) fn tr<'a>(&self, zh: &'a str, en: &'a str) -> &'a str {
        self.tool_labels.pick(zh, en)
    }

    pub fn toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some((msg.into(), is_error, Instant::now()));
    }

    /// 判断当前会话是否存在正在运行的后台任务（供主循环驱动轻量刷新节拍）。
    ///
    /// 返回:
    /// - 有后台任务运行时返回 `true`
    pub fn has_background_tasks(&self) -> bool {
        self.background.has_running()
            || (!self.connecting && self.subagents.watching())
            || self.has_running_parallel_session()
            || self.workers.has_pending_orchestration()
            || self.quota.refreshing
    }

    pub fn handle_quota_event(&mut self, ev: crate::quota::QuotaEvent) {
        self.quota.handle_event(ev);
    }

    /// 切换侧边栏 MCP 区块的展开/折叠状态并持久化用户偏好。
    pub(super) fn toggle_sidebar_mcp(&mut self) {
        self.sidebar_mcp_collapsed = !self.sidebar_mcp_collapsed;
        if !self.sidebar_mcp_collapsed {
            self.capabilities.refresh_if_stale(&self.cwd);
        }
        self.save_prefs();
    }

    /// 切换侧边栏 Skills 区块的展开/折叠状态并持久化用户偏好。
    pub(super) fn toggle_sidebar_skills(&mut self) {
        self.sidebar_skills_collapsed = !self.sidebar_skills_collapsed;
        if !self.sidebar_skills_collapsed {
            self.capabilities.refresh_if_stale(&self.cwd);
        }
        self.save_prefs();
    }

    /// 点击侧边栏 Skill 条目时将 `#<name> ` 插入输入框光标处，便于直接调用。
    pub(super) fn insert_sidebar_skill(&mut self, name: &str) {
        let token = format!("#{name} ");
        let before = self.editor.text_before_cursor();
        if !before.is_empty() && !before.ends_with(char::is_whitespace) {
            self.editor.insert_char(' ');
        }
        self.editor.insert_str(&token);
    }

    pub(super) fn refresh_quota_manual(&mut self) {
        if !self.quota.is_enabled() {
            self.toast(
                self.tr(
                    "当前 ACP 后端不支持自动配额查询",
                    "Quota polling is not supported for this ACP backend",
                ),
                true,
            );
            return;
        }
        if self.quota.refreshing {
            self.toast(self.tr("正在刷新配额用量…", "Refreshing quota usage…"), false);
            return;
        }
        if self.quota.maybe_refresh(crate::quota::QuotaRefreshReason::Manual) {
            self.toast(self.tr("正在刷新配额用量…", "Refreshing quota usage…"), false);
        }
    }

    /// 判断当前是否处于生成动效活跃态（包含前台回合与后台任务唤醒后的异步续答）。
    ///
    /// 返回:
    /// - 需要显示底行流光状态行并按 32ms 节拍刷新时返回 `true`
    pub fn is_generating(&self) -> bool {
        self.busy || self.async_turn_last_event.is_some()
    }

    /// 返回下一次应用内定时事件（Toast 过期或异步续答静默收尾）的剩余等待时长。
    ///
    /// 返回:
    /// - 有待触发定时器时返回 `Some(Duration)`，完全无定时需求时返回 `None`
    pub fn next_timer_delay(&self) -> Option<Duration> {
        let mut min_delay: Option<Duration> = None;
        let mut consider = |d: Duration| {
            min_delay = Some(match min_delay {
                Some(cur) => cur.min(d),
                None => d,
            });
        };
        if let Some((_, _, at)) = &self.toast {
            let rem = Duration::from_secs(3).saturating_sub(at.elapsed());
            consider(rem);
        }
        if let Some(at) = self.leader_pending {
            let rem = Duration::from_secs(2).saturating_sub(at.elapsed());
            consider(rem);
        }
        if let Some((_, at)) = self
            .picker
            .as_ref()
            .and_then(|p| p.delete_confirm.as_ref())
        {
            let rem = crate::ui::overlay::RESUME_DELETE_CONFIRM_TIMEOUT
                .saturating_sub(at.elapsed());
            consider(rem);
        }
        if let Some(last_ev) = self.async_turn_last_event
            && !self.busy
            && !self.background.has_foreground_tool()
        {
            let limit = if self.async_turn_saw_usage {
                Duration::from_millis(500)
            } else {
                Duration::from_millis(1500)
            };
            consider(limit.saturating_sub(last_ev.elapsed()));
        }
        if let Some(pending) = &self.pending_compact_summary {
            consider(pending.next_poll_at.saturating_duration_since(Instant::now()));
        }
        if let Some(bg_delay) = self.next_parallel_timer_delay() {
            consider(bg_delay);
        }
        if let Some(w_delay) = self.next_worker_timer_delay() {
            consider(w_delay);
        }
        if let Some(q_delay) = self.quota.next_refresh_delay() {
            consider(q_delay);
        }
        min_delay
    }

    /// 推进应用内定时状态：清理已过期的 Toast、后台并行会话计时器，以及异步续答静默收尾。
    ///
    /// 返回:
    /// - 状态发生变化（需要重绘一帧）时返回 `true`
    pub fn tick_timers(&mut self) -> bool {
        let mut changed = !self.connecting && self.subagents.poll(self.transcript.session_id.as_deref());
        if queue::poll_pending_compact_summary(
            &mut self.pending_compact_summary,
            &mut self.transcript,
            self.subagents.local_root(),
            Instant::now(),
        ) {
            changed = true;
        }
        changed |= self.tick_parallel_session_timers();
        changed |= self.tick_worker_timers();
        if self.quota.maybe_refresh(crate::quota::QuotaRefreshReason::Periodic) {
            changed = true;
        }
        // 1. 清理超时 3 秒的 Toast，确保清除后空闲循环零空转
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(3))
        {
            self.toast = None;
            changed = true;
        }
        if self
            .leader_pending
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(2))
        {
            self.leader_pending = None;
            changed = true;
        }
        if let Some(picker) = &mut self.picker
            && picker.delete_confirm.as_ref().is_some_and(|(_, at)| {
                at.elapsed() >= crate::ui::overlay::RESUME_DELETE_CONFIRM_TIMEOUT
            })
        {
            picker.delete_confirm = None;
            changed = true;
        }
        // 2. 服务端异步续答无 PromptFinished，静默超时且无前台工具时自动收尾补全 ▣ 结束行
        if let Some(last_ev) = self.async_turn_last_event
            && !self.busy
            && !self.background.has_foreground_tool()
        {
            let idle_limit = if self.async_turn_saw_usage {
                Duration::from_millis(500)
            } else {
                Duration::from_millis(1500)
            };
            if last_ev.elapsed() >= idle_limit {
                self.finish_async_turn();
                changed = true;
            }
        }
        changed
    }

    /// 标记服务端在 `busy == false` 期间主动推送了异步续答内容，启用底行流光动效并启动静默收尾计时。
    pub(super) fn mark_async_turn_activity(&mut self) {
        if self.busy || self.connecting {
            return;
        }
        let was_idle = self.async_turn_last_event.is_none();
        if was_idle {
            self.transcript.begin_turn();
            // 若当前展示的是非错误提示（如“后台任务已完成”），让位于实时流光状态行
            if self.toast.as_ref().is_some_and(|(_, is_err, _)| !*is_err) {
                self.toast = None;
            }
        }
        self.async_turn_last_event = Some(Instant::now());
        self.async_turn_saw_usage = false;
        if was_idle {
            self.sync_wechat_state();
        }
    }

    /// 结束当前异步续答回合，闭合未结束的思考块并写入 `▣` 轮次结束行。
    pub(super) fn finish_async_turn(&mut self) {
        if self.async_turn_last_event.take().is_none() {
            return;
        }
        self.async_turn_saw_usage = false;
        let label = self.turn_done_model_label();
        self.transcript.finish_turn(&label, "end_turn", None);
        self.notify_wechat_turn_finished();
        self.quota.maybe_refresh(crate::quota::QuotaRefreshReason::TurnFinished);
        self.capabilities.refresh_if_stale(&self.cwd);
        self.sync_wechat_state();
        self.flush_next_queued_message();
    }

    /// 组合写入轮次结束行 `▣` 的模型与思考等级标签。
    ///
    /// 返回:
    /// - 格式化后的模型标签字符串
    pub(super) fn turn_done_model_label(&self) -> String {
        let mut label = self.model_label();
        let effort = self.effort_label();
        if !effort.is_empty() {
            label.push_str(&format!(" ({effort})"));
        }
        label
    }

    pub fn model_label(&self) -> String {
        if let Some(opt) = self
            .config_options
            .iter()
            .find(|c| c.id == "model" || c.category == "model")
        {
            if let Some(choice) = opt.options.iter().find(|o| o.value == opt.current_value) {
                return choice.name.clone();
            }
            if !opt.current_value.is_empty() {
                return opt.current_value.clone();
            }
        }
        if self.fallback_model_name.is_empty() {
            self.tr("连接中…", "Connecting…").to_string()
        } else {
            self.fallback_model_name.clone()
        }
    }

    pub fn effort_label(&self) -> String {
        if let Some(opt) = self
            .config_options
            .iter()
            .find(|c| c.id == "thought_level" || c.category == "thought_level")
        {
            if let Some(choice) = opt.options.iter().find(|o| o.value == opt.current_value) {
                return choice.name.clone();
            }
            return opt.current_value.clone();
        }
        String::new()
    }

    pub fn mode_label(&self) -> String {
        if let Some(opt) = self
            .config_options
            .iter()
            .find(|c| c.id == "mode" || c.category == "mode")
        {
            if let Some(choice) = opt.options.iter().find(|o| o.value == opt.current_value) {
                return choice.name.clone();
            }
            return opt.current_value.clone();
        }
        self.modes
            .iter()
            .find(|m| m.id == self.current_mode)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| self.current_mode.clone())
    }

    /// 返回面向 `/` 补全菜单与 `Ctrl+P` 命令面板的远端斜杠命令列表；
    /// 若后端尚未广播 `compact`（如 `--resume` 冷恢复或切会话竞态），自动保底保留 `/compact`。
    pub(super) fn effective_remote_commands(&self) -> std::borrow::Cow<'_, [SlashCommandInfo]> {
        let has_compact = self.available_commands.iter().any(|cmd| {
            cmd.name
                .trim()
                .trim_start_matches('/')
                .eq_ignore_ascii_case("compact")
        });
        if has_compact {
            return std::borrow::Cow::Borrowed(&self.available_commands);
        }
        let mut cmds = Vec::with_capacity(self.available_commands.len() + 1);
        cmds.extend(self.available_commands.iter().cloned());
        cmds.push(SlashCommandInfo {
            name: "compact".into(),
            description: self
                .tr("压缩当前会话上下文", "Compact conversation context")
                .into(),
        });
        std::borrow::Cow::Owned(cmds)
    }

    /// 计算当前光标位置应展示的统一补全菜单（`/` 命令、`#` Skills、`@` 文件）。
    ///
    /// 返回:
    /// - 触发且未被本次 `Esc` 关闭时返回 `Some(CompletionMenu)`，否则返回 `None`
    pub fn active_completion_menu(&mut self) -> Option<CompletionMenu> {
        let full = self.editor.text().to_string();
        if let Some(dismissed) = &self.completion_dismissed_text {
            if dismissed == &full {
                return None;
            }
            self.completion_dismissed_text = None;
        }
        let before = self.editor.text_before_cursor().to_string();
        let remote_cmds = self.effective_remote_commands().into_owned();
        self.completion_cache.build_menu(
            &self.cwd,
            &full,
            &before,
            local_commands(self.tool_labels),
            &remote_cmds,
        )
    }

    /// 返回当前工作目录的 Git 分支名（按目录缓存 2 秒，零子进程开销）。
    fn current_git_branch(&mut self) -> Option<String> {
        let now = Instant::now();
        if let Some((cached_cwd, at, branch)) = &self.git_branch_cache
            && cached_cwd == &self.cwd
            && now.duration_since(*at) < Duration::from_secs(2)
        {
            return branch.clone();
        }
        let detected = crate::paths::git_branch_in(std::path::Path::new(&self.cwd));
        self.git_branch_cache = Some((self.cwd.clone(), now, detected.clone()));
        detected
    }

    pub fn render(&mut self, frame: &mut ratatui::Frame) {
        if self
            .picker
            .as_ref()
            .is_some_and(|p| p.kind == crate::ui::overlay::PickerKind::Resume)
        {
            self.refresh_resume_picker_items();
        }
        let completion_menu = self.active_completion_menu();
        if let Some(menu) = &completion_menu {
            self.completion_selected = self
                .completion_selected
                .min(menu.items.len().saturating_sub(1));
        } else {
            self.completion_selected = 0;
        }
        let git_branch = self.current_git_branch();
        let model = self.model_label();
        let effort = self.effort_label();
        let mode = self.mode_label();
        let toast = self.toast.as_ref().and_then(|(m, err, at)| {
            (at.elapsed() < Duration::from_secs(3)).then_some((m.as_str(), *err))
        });
        let permission = self.permission.as_ref().map(|(r, s)| (r, *s));
        let active_pending_images: Vec<PendingImage> = self
            .pending_images
            .iter()
            .filter(|img| self.editor.text().contains(&img.label))
            .cloned()
            .collect();
        let background_tasks = self.background.running_tasks();
        let sidebar_workers = self.build_sidebar_workers();
        let sidebar_sessions = self.build_sidebar_sessions();
        let active_worker_header = self.active_worker_header_info();
        let parallel_count = self.parallel_session_count();
        let queued_head_preview = self.queued_messages.front().map(QueuedMessage::preview);
        let view = ViewState {
            transcript: &self.transcript,
            editor: &self.editor,
            cwd: &self.cwd,
            git_branch: git_branch.as_deref(),
            agent_banner: &self.agent_banner,
            model_label: &model,
            effort_label: &effort,
            mode_label: &mode,
            tier: self.tier.as_deref(),
            busy: self.is_generating(),
            connecting: self.connecting,
            scroll: self.scroll,
            sidebar_scroll: self.sidebar_scroll,
            auto_follow: self.auto_follow,
            show_sidebar: self.show_sidebar,
            todo_bar_expanded: self.todo_bar_expanded,
            dragging_scrollbar: self.dragging_scrollbar,
            tool_labels: self.tool_labels,
            tick: self.tick,
            started_at: self.started_at,
            toast,
            background_tasks: &background_tasks,
            subagents: &self.subagents.agents,
            quota: &self.quota,
            capabilities: &self.capabilities,
            sidebar_mcp_collapsed: self.sidebar_mcp_collapsed,
            sidebar_skills_collapsed: self.sidebar_skills_collapsed,
            recent_sessions: &self.recent_sessions,
            sidebar_workers: &sidebar_workers,
            sidebar_sessions: &sidebar_sessions,
            active_worker_header: active_worker_header.as_ref(),
            parallel_count,
            completion_menu: completion_menu.as_ref(),
            completion_selected: self.completion_selected,
            pending_images: &active_pending_images,
            queued_mode: self.queued_mode,
            queued_count: self.queued_messages.len(),
            queued_head_preview: queued_head_preview.as_deref(),
            selection: self.selection,
            hover: &self.hover,
            picker: self.picker.as_ref(),
            permission,
            elicitation: self.elicitation.as_ref(),
            wechat_login: self.wechat.login_overlay.as_ref(),
        };
        let hits = crate::ui::draw(frame, &view, &mut self.md_cache);
        if self.auto_follow {
            self.scroll = hits
                .total_body_rows
                .saturating_sub(hits.visible_body_rows);
        } else {
            let max_s = hits
                .total_body_rows
                .saturating_sub(hits.visible_body_rows);
            self.scroll = self.scroll.min(max_s);
        }
        self.sidebar_scroll = self.sidebar_scroll.min(hits.sidebar.max_scroll);
        self.last_hits = hits;
    }

    pub(super) fn save_prefs(&self) {
        let prefs = UserPrefs {
            theme: theme::current_theme_id(),
            paint_bg: theme::paint_bg(),
            show_sidebar: self.show_sidebar,
            queued_mode: self.queued_mode,
            tool_labels: self.tool_labels,
            thought_compact: self.thought_compact,
            todos_compact: self.todos_compact,
            thought_level: self.preferred_thought_level.clone(),
            wechat_enabled: self.wechat.persisted_enabled,
            sidebar_mcp_collapsed: self.sidebar_mcp_collapsed,
            sidebar_skills_collapsed: self.sidebar_skills_collapsed,
        };
        prefs.save();
    }
}
