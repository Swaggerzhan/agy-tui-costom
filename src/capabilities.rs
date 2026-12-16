//! 侧边栏 MCP 服务器与模型可用 Skills 轻量探测与缓存。
//!
//! 探测规则：
//! - **MCP**：仅收集已启用的服务器名（如 `tavily`），不展开子工具；兼容工作区 `.mcp.json` /
//!   `.agents/mcp_config.json`、全局 `~/.gemini/config/mcp_config.json`、`~/.gemini/settings.json`、
//!   `~/.claude.json`、已启用插件的 `mcp_config.json` 及运行时 `~/.gemini/antigravity-cli/mcp/`。
//! - **Skills**：仅扫描用户级与工作区级 Skills（不含 `agy` 内置 `builtin/skills`），
//!   解析 `SKILL.md` frontmatter 并自动过滤 `disable-model-invocation: true` 的仅命令型 Skill。

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

/// 能力快照缓存刷新 TTL（仅在被动事件或切换展开时检查，不触发空闲轮询唤醒）。
const REFRESH_TTL: Duration = Duration::from_secs(15);
/// `skills.json` `inherits` 最大递归深度（防循环引用）。
const MAX_MANIFEST_DEPTH: usize = 8;

/// 工作区及用户级定制根子目录名（按 Antigravity 约定顺序）。
const AGENT_DOT_DIRS: &[&str] = &[".agents", ".agent", "_agents", "_agent"];

/// 侧边栏展示的 MCP 服务器名与模型可用 Skills 名快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilitiesSnapshot {
    pub mcp_servers: Vec<String>,
    pub skills: Vec<String>,
}

/// 侧边栏 MCP & Skills 能力缓存器（测试态默认关闭，避免读取宿主真实用户目录造成波动）。
#[derive(Debug, Default)]
pub struct CapabilitiesCache {
    enabled: bool,
    cwd: String,
    pub snapshot: CapabilitiesSnapshot,
    refreshed_at: Option<Instant>,
}

impl CapabilitiesCache {
    /// 构造默认关闭的能力缓存器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 启用本地能力扫描并立即刷新一次当前工作区快照。
    ///
    /// 参数:
    /// - `cwd`: 当前工作区目录路径
    pub fn enable(&mut self, cwd: &str) {
        self.enabled = true;
        self.refresh(cwd);
    }

    /// 判断侧边栏 MCP & Skills 展示是否已启用。
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// 注入离线 `--demo` 或单元测试用的确定性样例快照并启用展示。
    ///
    /// 参数:
    /// - `mcp_servers`: 示例 MCP 服务器名称列表
    /// - `skills`: 示例模型可用 Skills 名称列表
    pub fn set_snapshot(&mut self, mcp_servers: Vec<String>, skills: Vec<String>) {
        self.enabled = true;
        self.snapshot = CapabilitiesSnapshot {
            mcp_servers,
            skills,
        };
        self.refreshed_at = Some(Instant::now());
    }

    /// 立即刷新当前工作区的 MCP 与 Skills 快照（测试模式下不触碰真实宿主目录）。
    ///
    /// 参数:
    /// - `cwd`: 当前工作区目录路径
    pub fn refresh(&mut self, cwd: &str) {
        if !self.enabled || cfg!(test) {
            return;
        }
        self.cwd = cwd.to_string();
        self.snapshot = discover_capabilities(cwd);
        self.refreshed_at = Some(Instant::now());
    }

    /// 当工作区变化或超过缓存 TTL 时刷新快照。
    ///
    /// 参数:
    /// - `cwd`: 当前工作区目录路径
    pub fn refresh_if_stale(&mut self, cwd: &str) {
        if !self.enabled || cfg!(test) {
            return;
        }
        let stale = self.cwd != cwd
            || self
                .refreshed_at
                .is_none_or(|at| at.elapsed() >= REFRESH_TTL);
        if stale {
            self.refresh(cwd);
        }
    }
}

/// 扫描当前工作区与用户主目录，返回已启用的 MCP 服务器名与模型可用 Skills 名。
///
/// 参数:
/// - `cwd`: 当前工作区目录路径
///
/// 返回:
/// - 去重并按名称排序的 `CapabilitiesSnapshot`
pub fn discover_capabilities(cwd: &str) -> CapabilitiesSnapshot {
    let home = resolve_home_dir();
    discover_capabilities_with_home(Path::new(cwd), home.as_deref())
}

/// 按显式 `cwd` 与 `home` 根目录执行探测（便于无外部依赖的纯目录隔离单元测试）。
///
/// 参数:
/// - `cwd`: 工作区目录路径
/// - `home`: 可选用户主目录路径
///
/// 返回:
/// - 去重并按名称排序的 `CapabilitiesSnapshot`
pub fn discover_capabilities_with_home(cwd: &Path, home: Option<&Path>) -> CapabilitiesSnapshot {
    let ancestors = workspace_ancestors(cwd);
    let repo_root = ancestors.last().map(PathBuf::as_path).unwrap_or(cwd);
    let plugin_overrides = home
        .map(load_global_plugin_overrides)
        .unwrap_or_default();

    let mcp_servers = discover_mcp_servers(cwd, &ancestors, home, &plugin_overrides);
    let skills = discover_model_skills(&ancestors, repo_root, home, &plugin_overrides);

    CapabilitiesSnapshot {
        mcp_servers,
        skills,
    }
}

/// 从 `cwd` 向上追溯至 Git 仓库根目录（含 `.git` 文件或目录）；非 Git 目录仅返回 `cwd` 自身。
fn workspace_ancestors(cwd: &Path) -> Vec<PathBuf> {
    if cwd.as_os_str().is_empty() {
        return Vec::new();
    }
    let mut chain = Vec::new();
    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        chain.push(dir.to_path_buf());
        let git = dir.join(".git");
        if git.is_dir() || git.is_file() {
            return chain;
        }
        cur = dir.parent();
    }
    vec![cwd.to_path_buf()]
}

/// 读取 `~/.gemini/config/config.json` 中的 `plugins.<dir>.enabled` 开关覆盖表。
fn load_global_plugin_overrides(home: &Path) -> HashMap<String, bool> {
    let mut map = HashMap::new();
    let path = home.join(".gemini").join("config").join("config.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return map;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return map;
    };
    let Some(plugins) = val.get("plugins").and_then(Value::as_object) else {
        return map;
    };
    for (name, cfg) in plugins {
        if let Some(enabled) = cfg.get("enabled").and_then(Value::as_bool) {
            map.insert(name.clone(), enabled);
        }
    }
    map
}

/// 判断给定插件目录是否处于启用态（`config.json` 覆盖优先，其次检查 `plugin.json` 的 `disabled`）。
fn is_plugin_enabled(plugin_dir: &Path, overrides: &HashMap<String, bool>) -> bool {
    let manifest_path = [
        plugin_dir.join("plugin.json"),
        plugin_dir.join(".antigravity-plugin").join("plugin.json"),
        plugin_dir.join(".gemini-plugin").join("plugin.json"),
    ]
    .into_iter()
    .find(|p| p.is_file());

    let Some(manifest_path) = manifest_path else {
        return false;
    };
    if let Some(dir_name) = plugin_dir.file_name().and_then(|n| n.to_str())
        && let Some(&enabled) = overrides.get(dir_name)
    {
        return enabled;
    }
    if let Ok(raw) = std::fs::read_to_string(manifest_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && val.get("disabled").and_then(Value::as_bool) == Some(true)
    {
        return false;
    }
    true
}

/// 枚举某个 `plugins/` 目录下所有已启用的插件子目录。
fn enabled_plugin_dirs(plugins_root: &Path, overrides: &HashMap<String, bool>) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(plugins_root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.into_iter()
        .filter(|p| is_plugin_enabled(p, overrides))
        .collect()
}

/// 探测所有已启用的 MCP 服务器名称（去重并排序，高优先级配置决定开关状态）。
fn discover_mcp_servers(
    cwd: &Path,
    ancestors: &[PathBuf],
    home: Option<&Path>,
    plugin_overrides: &HashMap<String, bool>,
) -> Vec<String> {
    // key = lowercase server name, value = (original_name, enabled)
    let mut decided: HashMap<String, (String, bool)> = HashMap::new();

    // 1. 工作区祖先目录：.mcp.json、.<agents>/mcp_config.json 与已启用插件
    for dir in ancestors {
        collect_mcp_config_file(&dir.join(".mcp.json"), &mut decided);
        for dot in AGENT_DOT_DIRS {
            let dot_dir = dir.join(dot);
            collect_mcp_config_file(&dot_dir.join("mcp_config.json"), &mut decided);
            for plugin_dir in enabled_plugin_dirs(&dot_dir.join("plugins"), plugin_overrides) {
                collect_mcp_config_file(&plugin_dir.join("mcp_config.json"), &mut decided);
            }
        }
    }

    // 2. 全局用户配置：~/.gemini/config/mcp_config.json、~/.gemini/settings.json、插件与 ~/.claude.json
    if let Some(home_dir) = home {
        let gemini_cfg = home_dir.join(".gemini").join("config");
        collect_mcp_config_file(&gemini_cfg.join("mcp_config.json"), &mut decided);
        collect_mcp_config_file(
            &home_dir.join(".gemini").join("settings.json"),
            &mut decided,
        );
        for plugin_dir in enabled_plugin_dirs(&gemini_cfg.join("plugins"), plugin_overrides) {
            collect_mcp_config_file(&plugin_dir.join("mcp_config.json"), &mut decided);
        }
        collect_claude_json_mcp(&home_dir.join(".claude.json"), cwd, &mut decided);

        // 3. Antigravity CLI 运行时 MCP 工具目录（~/.gemini/antigravity-cli/mcp/<server>/）
        let runtime_mcp_dir = home_dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("mcp");
        if let Ok(entries) = std::fs::read_dir(runtime_mcp_dir) {
            let mut children: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            children.sort();
            for dir in children {
                let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let trimmed = name.trim();
                if trimmed.is_empty() || trimmed.starts_with('.') {
                    continue;
                }
                decided
                    .entry(trimmed.to_ascii_lowercase())
                    .or_insert_with(|| (trimmed.to_string(), true));
            }
        }
    }

    let mut names: Vec<String> = decided
        .into_values()
        .filter_map(|(name, enabled)| enabled.then_some(name))
        .collect();
    sort_names_ci(&mut names);
    names
}

/// 从标准 `{ "mcpServers": { "<name>": { "disabled": bool, ... } } }` 文件收集服务器开关状态。
fn collect_mcp_config_file(path: &Path, decided: &mut HashMap<String, (String, bool)>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    collect_mcp_servers_map(val.get("mcpServers"), decided);
}

/// 兼容 Claude Code `~/.claude.json`（优先当前项目 `projects[cwd].mcpServers`，再回退顶层 `mcpServers`）。
fn collect_claude_json_mcp(
    path: &Path,
    cwd: &Path,
    decided: &mut HashMap<String, (String, bool)>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    if let Some(cwd_str) = cwd.to_str()
        && let Some(proj) = val.pointer("/projects").and_then(|p| p.get(cwd_str))
    {
        collect_mcp_servers_map(proj.get("mcpServers"), decided);
    }
    collect_mcp_servers_map(val.get("mcpServers"), decided);
}

fn collect_mcp_servers_map(
    servers_val: Option<&Value>,
    decided: &mut HashMap<String, (String, bool)>,
) {
    let Some(map) = servers_val.and_then(Value::as_object) else {
        return;
    };
    for (name, cfg) in map {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let disabled = cfg
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        decided
            .entry(trimmed.to_ascii_lowercase())
            .or_insert_with(|| (trimmed.to_string(), !disabled));
    }
}

/// 扫描用户与工作区级模型可用 Skills（不含 `builtin/skills`，自动过滤 `disable-model-invocation: true`）。
fn discover_model_skills(
    ancestors: &[PathBuf],
    repo_root: &Path,
    home: Option<&Path>,
    plugin_overrides: &HashMap<String, bool>,
) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    let mut visited_manifests: HashSet<PathBuf> = HashSet::new();

    // 1. 工作区祖先目录（就近目录优先级最高，覆盖全局同名 Skill）
    for dir in ancestors {
        for dot in AGENT_DOT_DIRS {
            let dot_dir = dir.join(dot);
            scan_skill_dir(&dot_dir.join("skills"), None, &[], &mut seen, &mut out);
        }
        scan_skill_dir(&dir.join(".claude").join("skills"), None, &[], &mut seen, &mut out);
        scan_skill_dir(&dir.join(".gemini").join("skills"), None, &[], &mut seen, &mut out);

        for dot in AGENT_DOT_DIRS {
            let dot_dir = dir.join(dot);
            let manifest = dot_dir.join("skills.json");
            if manifest.is_file() {
                scan_skills_manifest(
                    &manifest,
                    dir,
                    repo_root,
                    home,
                    0,
                    &mut visited_manifests,
                    &mut seen,
                    &mut out,
                );
            }
            for plugin_dir in enabled_plugin_dirs(&dot_dir.join("plugins"), plugin_overrides) {
                scan_skill_dir(&plugin_dir.join("skills"), None, &[], &mut seen, &mut out);
            }
        }
    }

    // 2. 全局用户目录（不含 ~/.gemini/antigravity-cli/builtin/skills）
    if let Some(home_dir) = home {
        let gemini_cfg = home_dir.join(".gemini").join("config");
        for root in [
            gemini_cfg.join("skills"),
            home_dir.join(".agents").join("skills"),
            home_dir.join(".claude").join("skills"),
            home_dir.join(".gemini").join("skills"),
        ] {
            scan_skill_dir(&root, None, &[], &mut seen, &mut out);
        }
        let global_manifest = gemini_cfg.join("skills.json");
        if global_manifest.is_file() {
            scan_skills_manifest(
                &global_manifest,
                &gemini_cfg,
                repo_root,
                home,
                0,
                &mut visited_manifests,
                &mut seen,
                &mut out,
            );
        }
        for plugin_dir in enabled_plugin_dirs(&gemini_cfg.join("plugins"), plugin_overrides) {
            scan_skill_dir(&plugin_dir.join("skills"), None, &[], &mut seen, &mut out);
        }
    }

    sort_names_ci(&mut out);
    out
}

/// 扫描单个 `skills/` 目录下一级子目录中的 `SKILL.md`。
fn scan_skill_dir(
    root: &Path,
    include_only: Option<&[String]>,
    exclude: &[String],
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    children.sort();

    for dir in children {
        let Some(dir_name) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !matches_entry_filters(&dir, dir_name, include_only, exclude) {
            continue;
        }
        let skill_md = dir.join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        let meta = parse_skill_frontmatter(&skill_md, dir_name);
        if meta.name.is_empty() {
            continue;
        }
        // 高优先级同名 Skill 先占位：即便其禁用模型调用，也不回退暴露低优先级同名副本
        if seen.insert(meta.name.to_ascii_lowercase()) && !meta.disable_model_invocation {
            out.push(meta.name);
        }
    }
}

/// 解析 `skills.json` 清单中的 `entries` 与 `inherits`。
#[allow(clippy::too_many_arguments)]
fn scan_skills_manifest(
    manifest_path: &Path,
    base_dir: &Path,
    repo_root: &Path,
    home: Option<&Path>,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    if depth >= MAX_MANIFEST_DEPTH {
        return;
    }
    let canon = manifest_path
        .canonicalize()
        .unwrap_or_else(|_| manifest_path.to_path_buf());
    if !visited.insert(canon) {
        return;
    }
    let Ok(raw) = std::fs::read_to_string(manifest_path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };

    if let Some(entries) = val.get("entries").and_then(Value::as_array) {
        for entry in entries {
            let Some(raw_path) = entry.get("path").and_then(Value::as_str) else {
                continue;
            };
            let Some(target) = resolve_manifest_path(raw_path, base_dir, repo_root, home) else {
                continue;
            };
            let include_only = extract_string_array(entry.get("include_only"));
            let exclude = extract_string_array(entry.get("exclude")).unwrap_or_default();
            scan_skill_dir(&target, include_only.as_deref(), &exclude, seen, out);
        }
    }

    if let Some(inherits) = val.get("inherits").and_then(Value::as_array) {
        for inh in inherits {
            let Some(raw_path) = inh.get("path").and_then(Value::as_str) else {
                continue;
            };
            let Some(target) = resolve_manifest_path(raw_path, base_dir, repo_root, home) else {
                continue;
            };
            let parent = target.parent().unwrap_or(base_dir);
            scan_skills_manifest(
                &target,
                parent,
                repo_root,
                home,
                depth + 1,
                visited,
                seen,
                out,
            );
        }
    }
}

fn resolve_manifest_path(
    raw: &str,
    base_dir: &Path,
    repo_root: &Path,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return home.map(|h| h.join(rest));
    }
    let p = PathBuf::from(trimmed);
    if p.is_absolute() {
        return Some(p);
    }
    let rel_base = base_dir.join(&p);
    if rel_base.exists() {
        return Some(rel_base);
    }
    Some(repo_root.join(p))
}

fn extract_string_array(val: Option<&Value>) -> Option<Vec<String>> {
    let arr = val?.as_array()?;
    Some(
        arr.iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
    )
}

fn matches_entry_filters(
    dir: &Path,
    dir_name: &str,
    include_only: Option<&[String]>,
    exclude: &[String],
) -> bool {
    let path_norm = dir.to_string_lossy().replace('\\', "/");
    if let Some(includes) = include_only
        && !includes.iter().any(|pat| {
            !pat.starts_with('/')
                && !pat.contains("..")
                && (pat == dir_name || path_norm.ends_with(&format!("/{pat}")))
        })
    {
        return false;
    }
    !exclude.iter().any(|pat| {
        if pat.contains('/') {
            path_norm.ends_with(pat)
        } else {
            pat == dir_name
        }
    })
}

#[derive(Debug, PartialEq, Eq)]
struct SkillFrontmatter {
    name: String,
    disable_model_invocation: bool,
}

/// 读取 `SKILL.md` 头部最多 4KB，提取 `name` 与 `disable-model-invocation` 字段。
fn parse_skill_frontmatter(path: &Path, fallback_name: &str) -> SkillFrontmatter {
    let Ok(file) = std::fs::File::open(path) else {
        return SkillFrontmatter {
            name: fallback_name.to_string(),
            disable_model_invocation: false,
        };
    };
    let mut buf = String::new();
    let _ = file.take(4096).read_to_string(&mut buf);
    let trimmed = buf.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return SkillFrontmatter {
            name: fallback_name.to_string(),
            disable_model_invocation: false,
        };
    };

    let mut name = String::new();
    let mut disable_model_invocation = false;

    for raw_line in rest.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim() == "---" {
            break;
        }
        // 忽略缩进的多行块内容或嵌套字段，仅匹配顶层键
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        if let Some(val) = line.strip_prefix("name:") {
            name = unquote_yaml_scalar(val);
        } else if let Some(val) = line
            .strip_prefix("disable-model-invocation:")
            .or_else(|| line.strip_prefix("disable_model_invocation:"))
        {
            disable_model_invocation = unquote_yaml_scalar(val).eq_ignore_ascii_case("true");
        }
    }

    if name.is_empty() {
        name = fallback_name.to_string();
    }
    SkillFrontmatter {
        name,
        disable_model_invocation,
    }
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        return s[1..s.len() - 1].trim().to_string();
    }
    s.to_string()
}

fn sort_names_ci(names: &mut [String]) {
    names.sort_by(|a, b| {
        a.to_ascii_lowercase()
            .cmp(&b.to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });
}

fn resolve_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn discovers_model_usable_user_and_workspace_skills_filtering_disabled_and_builtins() {
        let base = std::env::temp_dir().join(format!(
            "agy_tui_capabilities_skills_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let repo = base.join("repo");
        let sub = repo.join("packages/app");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();

        // 1. 用户级 ~/.agents/skills（含可用与 disable-model-invocation: true 两类）
        write_file(
            &home.join(".agents/skills/commit/SKILL.md"),
            "---\nname: commit\ndescription: Git commit\n---\nbody\n",
        );
        write_file(
            &home.join(".agents/skills/handoff/SKILL.md"),
            "---\nname: handoff\ndescription: User only\ndisable-model-invocation: true\n---\nbody\n",
        );
        write_file(
            &home.join(".agents/skills/overridden/SKILL.md"),
            "---\nname: overridden\ndescription: Global enabled\n---\nbody\n",
        );
        // 2. 全局 ~/.gemini/config/skills
        write_file(
            &home.join(".gemini/config/skills/global-guide/SKILL.md"),
            "---\nname: global-guide\n---\nbody\n",
        );
        // 3. builtin/skills 必须被忽略
        write_file(
            &home.join(".gemini/antigravity-cli/builtin/skills/agy-customizations/SKILL.md"),
            "---\nname: agy-customizations\n---\nbody\n",
        );
        // 4. 工作区根 .agents/skills：新增一个可用 Skill，并用 disable-model-invocation 屏蔽同名全局 Skill
        write_file(
            &repo.join(".agents/skills/repo-skill/SKILL.md"),
            "---\nname: repo-skill\n---\nbody\n",
        );
        write_file(
            &repo.join(".agents/skills/overridden/SKILL.md"),
            "---\nname: overridden\ndisable-model-invocation: true\n---\nbody\n",
        );
        // 5. 工作区 skills.json 声明的额外目录（带 exclude）
        write_file(
            &repo.join("shared_skills/team-lint/SKILL.md"),
            "---\nname: team-lint\n---\nbody\n",
        );
        write_file(
            &repo.join("shared_skills/skip-me/SKILL.md"),
            "---\nname: skip-me\n---\nbody\n",
        );
        write_file(
            &repo.join(".agents/skills.json"),
            r#"{"entries":[{"path":"shared_skills","exclude":["skip-me"]}]}"#,
        );

        let snap = discover_capabilities_with_home(&sub, Some(&home));
        assert_eq!(
            snap.skills,
            vec!["commit", "global-guide", "repo-skill", "team-lint"]
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn discovers_enabled_mcp_server_names_respecting_disabled_flags_and_plugins() {
        let base = std::env::temp_dir().join(format!(
            "agy_tui_capabilities_mcp_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        // 1. 全局 mcp_config.json：tavily 启用，legacy-db 禁用
        write_file(
            &home.join(".gemini/config/mcp_config.json"),
            r#"{
                "mcpServers": {
                    "tavily": { "disabled": false, "serverUrl": "https://example.test/mcp" },
                    "legacy-db": { "disabled": true, "command": "db-mcp" }
                }
            }"#,
        );
        // 2. 运行时目录包含 tavily（带多个子工具 JSON）、legacy-db（残留目录，应被 disabled 屏蔽）及 runtime-only
        write_file(
            &home.join(".gemini/antigravity-cli/mcp/tavily/tavily_search.json"),
            r#"{"name":"tavily_search"}"#,
        );
        write_file(
            &home.join(".gemini/antigravity-cli/mcp/tavily/tavily_extract.json"),
            r#"{"name":"tavily_extract"}"#,
        );
        write_file(
            &home.join(".gemini/antigravity-cli/mcp/legacy-db/query.json"),
            r#"{"name":"query"}"#,
        );
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli/mcp/runtime-only")).unwrap();

        // 3. 工作区 .mcp.json 声明 context7
        write_file(
            &repo.join(".mcp.json"),
            r#"{"mcpServers":{"context7":{"url":"https://ctx.test/mcp"}}}"#,
        );

        // 4. 插件 MCP：启用插件加载，被 config.json 禁用的插件跳过
        write_file(
            &home.join(".gemini/config/config.json"),
            r#"{"plugins":{"muted-plugin":{"enabled":false}}}"#,
        );
        write_file(
            &home.join(".gemini/config/plugins/active-plugin/plugin.json"),
            r#"{"name":"active-plugin"}"#,
        );
        write_file(
            &home.join(".gemini/config/plugins/active-plugin/mcp_config.json"),
            r#"{"mcpServers":{"plugin-srv":{"command":"p"}}}"#,
        );
        write_file(
            &home.join(".gemini/config/plugins/muted-plugin/plugin.json"),
            r#"{"name":"muted-plugin"}"#,
        );
        write_file(
            &home.join(".gemini/config/plugins/muted-plugin/mcp_config.json"),
            r#"{"mcpServers":{"muted-srv":{"command":"m"}}}"#,
        );

        let snap = discover_capabilities_with_home(&repo, Some(&home));
        assert_eq!(
            snap.mcp_servers,
            vec!["context7", "plugin-srv", "runtime-only", "tavily"]
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
