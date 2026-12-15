# agy-tui

## 快捷键

### Leader 前缀（`Ctrl+N`，2 秒超时）

| 快捷键 | 功能 |
| --- | --- |
| `Ctrl+N` → `q` | 退出 `agy-tui` |
| `Ctrl+N` → `m` | 打开模型选择器 |
| `Ctrl+N` → `l` | 输入框非空时清空输入；空时切到下一个 Worker |
| `Ctrl+N` → `h` | 切到上一个 Worker |
| `Ctrl+N` → `j` | 切到第一个 Worker |
| `Ctrl+N` → `k` | 从 Worker 返回父会话 |
| `Ctrl+N` → `Esc` / `Ctrl+N` | 取消 Leader 等待态 |

### 滚动与消息跳转

| 快捷键 | 功能 |
| --- | --- |
| `Ctrl+U` / `Ctrl+D` | 正文半页向上 / 向下滚动 |
| `Home` / `End` | 滚到对话顶部 / 滚到底部并恢复自动跟随 |
| `Alt+K` / `Alt+J` | 跳到上一条 / 下一条用户消息 |
| `Alt+U` | 跳到最后一条用户消息 |

### 命令面板、输入编辑与 `/session`

| 快捷键 | 功能 |
| --- | --- |
| `Ctrl+P` | 打开命令面板 |
| `Alt+B` / `Alt+Left` / `Ctrl+Left` | 输入框按词向左移动 |
| `Alt+F` / `Alt+Right` / `Ctrl+Right` | 输入框按词向右移动 |
| `/session` + `Tab` | 补全选中 `/session` 时直接打开会话列表 |
| `/session` 内 `Ctrl+D` × 2 | 二次确认并删除高亮会话（`Esc` 取消确认） |

## 其他定制

- **默认免权限弹窗**：默认启动命令为 `agy acp --dangerously-skip-permissions`。
- **`/session` 会话列表**：仅展示当前目录会话，实时显示运行中状态与活动；绿色仅用于已完成未读（`Done`），普通已连接/空闲会话为灰色。
- **tmux 剪贴板**：在 `tmux` 内自动用 DCS passthrough 包裹 OSC 52，支持远程 SSH + tmux 复制到本地剪贴板。

## 编译（Linux 静态 musl）

```bash
CC_x86_64_unknown_linux_musl=musl-gcc cargo build --release --target x86_64-unknown-linux-musl
```

---

原项目：<https://github.com/jswysnemc/agy-tui> · 遵循 [AGPL-3.0-or-later](LICENSE) 开源许可。
