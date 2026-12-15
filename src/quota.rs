//! 账号配额（`agy usage --json`）异步拉取、本地快照缓存与自适应刷新调度。
//!
//! 刷新策略参考 `@slkiser/opencode-quota`：
//! - 启动时秒读本地缓存快照，同时在后台异步拉取一次最新配额；
//! - 每轮回复完成后，若距上次尝试超过 30 秒则触发一次后台刷新；
//! - 空闲时每 5 分钟定时刷新一次；
//! - 同一时刻严格单飞（single-flight），拉取失败保留旧值并按 1m -> 15m 指数退避；
//! - 手动触发（`/usage` 或点击侧边栏 Usage 区块）无冷却间隔，立即发起后台刷新。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// 空闲周期刷新间隔（5 分钟，与 `opencode-quota` 默认 `minIntervalMs` 一致）。
pub const IDLE_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
/// 回合结束触发的最小刷新间隔（30 秒，与 `opencode-quota` `TURN_MIN_INTERVAL_MS` 一致）。
pub const TURN_MIN_INTERVAL: Duration = Duration::from_secs(30);
/// 首次失败退避时长（1 分钟）。
const BACKOFF_FIRST: Duration = Duration::from_secs(60);
/// 失败退避上限（15 分钟）。
const BACKOFF_MAX: Duration = Duration::from_secs(15 * 60);
/// 单次 `agy usage --json` 子进程超时上限。
const FETCH_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaRefreshReason {
    Startup,
    TurnFinished,
    Periodic,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QuotaBucket {
    pub id: String,
    pub window: String,
    pub remaining_fraction: f64,
    #[serde(default)]
    pub reset_time: Option<String>,
}

impl QuotaBucket {
    /// 返回已用百分比（`0.0..=100.0`），由后端 `remaining_fraction` 换算而来。
    pub fn used_pct(&self) -> f64 {
        ((1.0 - self.remaining_fraction.clamp(0.0, 1.0)) * 100.0).clamp(0.0, 100.0)
    }

    /// 返回侧边栏紧凑窗口标签（`5h` / `7d`）。
    pub fn short_label(&self) -> &str {
        match self.window.as_str() {
            "5h" => "5h",
            "weekly" => "7d",
            other => other,
        }
    }

    /// 格式化距离 `reset_time` 的紧凑倒计时（如 `1h30m`、`5d20h`、`45m`）。
    pub fn format_reset_countdown(&self, now_unix: i64) -> String {
        let Some(ts) = self.reset_time.as_deref() else {
            return String::new();
        };
        let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts.trim()) else {
            return String::new();
        };
        let rem = dt.timestamp().saturating_sub(now_unix);
        if rem <= 0 {
            return String::new();
        }
        format_compact_duration(rem)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QuotaGroup {
    pub name: String,
    pub buckets: Vec<QuotaBucket>,
}

impl QuotaGroup {
    /// 返回适配窄侧边栏的精简分组名。
    pub fn short_name(&self) -> &str {
        let trimmed = self.name.trim();
        if trimmed.eq_ignore_ascii_case("Gemini Models") {
            "Gemini"
        } else if trimmed.eq_ignore_ascii_case("Claude and GPT models") {
            "Claude / GPT"
        } else {
            trimmed
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QuotaSnapshot {
    pub fetched_at_unix: i64,
    pub groups: Vec<QuotaGroup>,
}

#[derive(Debug)]
pub enum QuotaEvent {
    Fetched(Result<QuotaSnapshot, String>),
}

#[derive(Debug, Default)]
pub struct QuotaTracker {
    pub snapshot: Option<QuotaSnapshot>,
    pub refreshing: bool,
    pub last_error: Option<String>,
    enabled: bool,
    agy_program: String,
    last_attempt_at: Option<Instant>,
    consecutive_failures: u32,
    tx: Option<mpsc::UnboundedSender<QuotaEvent>>,
}

impl QuotaTracker {
    /// 构造配额跟踪器；非测试环境会立即读取本地缓存快照以实现首帧秒开。
    pub fn new() -> Self {
        let snapshot = if cfg!(test) {
            None
        } else {
            load_cached_snapshot()
        };
        Self {
            snapshot,
            refreshing: false,
            last_error: None,
            enabled: false,
            agy_program: "agy".to_string(),
            last_attempt_at: None,
            consecutive_failures: 0,
            tx: None,
        }
    }

    /// 绑定异步回传通道与 `agy` 可执行路径（仅本地 `agy acp` 后端启用）。
    pub fn enable(&mut self, agy_program: String, tx: mpsc::UnboundedSender<QuotaEvent>) {
        self.enabled = true;
        self.agy_program = agy_program;
        self.tx = Some(tx);
    }

    /// 判断配额跟踪是否已启用。
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// 计算下次需要周期唤醒刷新配额的剩余等待时长（供主循环 `next_timer_delay` 零空转调度）。
    pub fn next_refresh_delay(&self) -> Option<Duration> {
        if !self.enabled || self.refreshing {
            return None;
        }
        let target = self.required_wait(QuotaRefreshReason::Periodic);
        let Some(last) = self.last_attempt_at else {
            return Some(Duration::ZERO);
        };
        Some(target.saturating_sub(last.elapsed()))
    }

    /// 按触发原因与冷却/退避规则决定是否发起一次后台 `agy usage --json` 拉取。
    ///
    /// 返回:
    /// - 实际发起后台任务返回 `true`，被单飞或冷却跳过返回 `false`
    pub fn maybe_refresh(&mut self, reason: QuotaRefreshReason) -> bool {
        if !self.enabled || self.refreshing {
            return false;
        }
        let Some(tx) = self.tx.clone() else {
            return false;
        };
        if !self.is_due(reason) {
            return false;
        }
        self.refreshing = true;
        self.last_attempt_at = Some(Instant::now());
        let program = self.agy_program.clone();
        tokio::spawn(async move {
            let res = fetch_usage_json(&program).await;
            let _ = tx.send(QuotaEvent::Fetched(res));
        });
        true
    }

    /// 处理后台拉取完成事件：成功时更新并落盘缓存，失败时保留旧快照并累加退避计数。
    pub fn handle_event(&mut self, ev: QuotaEvent) {
        match ev {
            QuotaEvent::Fetched(Ok(snap)) => {
                self.refreshing = false;
                self.consecutive_failures = 0;
                self.last_error = None;
                self.snapshot = Some(snap.clone());
                if !cfg!(test) {
                    save_cached_snapshot(&snap);
                }
            }
            QuotaEvent::Fetched(Err(err)) => {
                self.refreshing = false;
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                self.last_error = Some(err);
            }
        }
    }

    fn is_due(&self, reason: QuotaRefreshReason) -> bool {
        if reason == QuotaRefreshReason::Manual {
            return true;
        }
        if reason == QuotaRefreshReason::Startup && self.last_attempt_at.is_none() {
            if let Some(snap) = &self.snapshot {
                let age_secs = chrono::Utc::now()
                    .timestamp()
                    .saturating_sub(snap.fetched_at_unix);
                if age_secs >= 0 && (age_secs as u64) < TURN_MIN_INTERVAL.as_secs() {
                    return false;
                }
            }
            return true;
        }
        let Some(last) = self.last_attempt_at else {
            return true;
        };
        last.elapsed() >= self.required_wait(reason)
    }

    fn required_wait(&self, reason: QuotaRefreshReason) -> Duration {
        let base = match reason {
            QuotaRefreshReason::Manual => Duration::ZERO,
            QuotaRefreshReason::Startup | QuotaRefreshReason::TurnFinished => TURN_MIN_INTERVAL,
            QuotaRefreshReason::Periodic => IDLE_REFRESH_INTERVAL,
        };
        if self.consecutive_failures > 0 {
            base.max(backoff_duration(self.consecutive_failures))
        } else {
            base
        }
    }
}

fn backoff_duration(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(6);
    let secs = BACKOFF_FIRST.as_secs().saturating_mul(1u64 << shift);
    Duration::from_secs(secs.min(BACKOFF_MAX.as_secs()))
}

fn format_compact_duration(secs: i64) -> String {
    let total_mins = (secs.max(0) + 59) / 60;
    let days = total_mins / (24 * 60);
    let hours = (total_mins % (24 * 60)) / 60;
    let mins = total_mins % 60;
    if days > 0 {
        if hours > 0 {
            format!("{days}d{hours}h")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{hours}h{mins}m")
        } else {
            format!("{hours}h")
        }
    } else {
        format!("{mins}m")
    }
}

/// 格式化配额快照的相对刷新耗时（如 `刚刚`、`2m`）。
pub fn format_snapshot_age(fetched_at_unix: i64, now_unix: i64, english: bool) -> String {
    let diff = now_unix.saturating_sub(fetched_at_unix);
    if diff < 60 {
        return if english { "now" } else { "刚刚" }.to_string();
    }
    let mins = diff / 60;
    if mins < 60 {
        return if english {
            format!("{mins}m")
        } else {
            format!("{mins}m前")
        };
    }
    let hours = mins / 60;
    if hours < 24 {
        return if english {
            format!("{hours}h")
        } else {
            format!("{hours}h前")
        };
    }
    let days = hours / 24;
    if english {
        format!("{days}d")
    } else {
        format!("{days}d前")
    }
}

async fn fetch_usage_json(program: &str) -> Result<QuotaSnapshot, String> {
    use std::process::Stdio;

    let mut cmd = tokio::process::Command::new(program);
    cmd.args(["usage", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .map_err(|e| format!("无法执行 {program} usage: {e}"))?;
    let output = tokio::time::timeout(FETCH_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| "获取配额超时".to_string())?
        .map_err(|e| format!("读取配额输出失败: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("agy usage 退出码 {}", output.status)
        } else {
            stderr
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_agy_usage_json(&stdout, chrono::Utc::now().timestamp())
}

/// 解析 `agy usage --json` 输出为结构化 `QuotaSnapshot`（桶顺序固定为 `5h` 在前、`weekly`/`7d` 在后）。
pub fn parse_agy_usage_json(raw: &str, now_unix: i64) -> Result<QuotaSnapshot, String> {
    let start = raw
        .find('{')
        .ok_or_else(|| "agy usage 未返回有效 JSON".to_string())?;
    let val: serde_json::Value =
        serde_json::from_str(&raw[start..]).map_err(|e| format!("解析配额 JSON 失败: {e}"))?;
    let groups_val = val
        .pointer("/command/data/groups")
        .or_else(|| val.pointer("/data/groups"))
        .or_else(|| val.get("groups"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| "配额 JSON 缺少 groups 字段".to_string())?;

    let mut groups = Vec::with_capacity(groups_val.len());
    for g in groups_val {
        let name = g
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Quota")
            .trim()
            .to_string();
        let mut buckets = Vec::new();
        if let Some(arr) = g.get("buckets").and_then(|v| v.as_array()) {
            for b in arr {
                let id = b
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let window = b
                    .get("window")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let Some(remaining_fraction) =
                    b.get("remaining_fraction").and_then(|v| v.as_f64())
                else {
                    continue;
                };
                let reset_time = b
                    .get("reset_time")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                buckets.push(QuotaBucket {
                    id,
                    window,
                    remaining_fraction: remaining_fraction.clamp(0.0, 1.0),
                    reset_time,
                });
            }
        }
        // 统一让 5h 排在 7d (weekly) 前面，其余保持原序
        buckets.sort_by_key(|b| match b.window.as_str() {
            "5h" => 0u8,
            "weekly" => 1u8,
            _ => 2u8,
        });
        if !buckets.is_empty() {
            groups.push(QuotaGroup { name, buckets });
        }
    }
    if groups.is_empty() {
        return Err("配额数据为空".to_string());
    }
    Ok(QuotaSnapshot {
        fetched_at_unix: now_unix,
        groups,
    })
}

fn cache_path() -> Option<PathBuf> {
    let prefs = crate::paths::prefs_path()?;
    Some(prefs.parent()?.join("quota_cache.json"))
}

fn load_cached_snapshot() -> Option<QuotaSnapshot> {
    let path = cache_path()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let snap: QuotaSnapshot = serde_json::from_str(&raw).ok()?;
    if snap.groups.is_empty() {
        return None;
    }
    Some(snap)
}

fn save_cached_snapshot(snap: &QuotaSnapshot) {
    let Some(path) = cache_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(snap) {
        let _ = std::fs::write(path, json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_usage_json_sorts_5h_before_weekly_and_computes_used_pct() {
        let sample = r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.85, "reset_time": "2026-12-21T13:05:46Z"},
                                {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.87, "reset_time": "2026-12-15T18:01:20Z"}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.75, "reset_time": "2026-12-21T13:39:28Z"},
                                {"id": "3p-5h", "window": "5h", "remaining_fraction": 1.0}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-15T16:31:20Z")
            .unwrap()
            .timestamp();
        let snap = parse_agy_usage_json(sample, now).expect("parse ok");
        assert_eq!(snap.groups.len(), 2);
        assert_eq!(snap.groups[0].short_name(), "Gemini");
        assert_eq!(snap.groups[0].buckets[0].short_label(), "5h");
        assert!((snap.groups[0].buckets[0].used_pct() - 13.0).abs() < 0.01);
        assert_eq!(snap.groups[0].buckets[0].format_reset_countdown(now), "1h30m");
        assert_eq!(snap.groups[0].buckets[1].short_label(), "7d");
        assert!((snap.groups[0].buckets[1].used_pct() - 15.0).abs() < 0.01);

        assert_eq!(snap.groups[1].short_name(), "Claude / GPT");
        assert_eq!(snap.groups[1].buckets[0].short_label(), "5h");
        assert!((snap.groups[1].buckets[0].used_pct() - 0.0).abs() < 0.01);
        assert_eq!(snap.groups[1].buckets[0].format_reset_countdown(now), "");
        assert_eq!(snap.groups[1].buckets[1].short_label(), "7d");
        assert!((snap.groups[1].buckets[1].used_pct() - 25.0).abs() < 0.01);
    }

    #[test]
    fn tracker_backoff_and_error_keeps_previous_snapshot() {
        let mut tracker = QuotaTracker::new();
        let snap = QuotaSnapshot {
            fetched_at_unix: 1000,
            groups: vec![QuotaGroup {
                name: "Gemini Models".into(),
                buckets: vec![QuotaBucket {
                    id: "gemini-5h".into(),
                    window: "5h".into(),
                    remaining_fraction: 0.8,
                    reset_time: None,
                }],
            }],
        };
        tracker.handle_event(QuotaEvent::Fetched(Ok(snap.clone())));
        assert_eq!(tracker.snapshot.as_ref(), Some(&snap));
        assert_eq!(tracker.consecutive_failures, 0);

        tracker.handle_event(QuotaEvent::Fetched(Err("network down".into())));
        assert_eq!(tracker.snapshot.as_ref(), Some(&snap));
        assert_eq!(tracker.consecutive_failures, 1);
        assert_eq!(tracker.last_error.as_deref(), Some("network down"));
        assert_eq!(
            tracker.required_wait(QuotaRefreshReason::TurnFinished),
            Duration::from_secs(60)
        );
    }
}
