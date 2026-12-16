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
| `Ctrl+U` / `Ctrl+D` | 正文 1/4 页向上 / 向下滚动 |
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

- **默认英文界面（支持 `/tools zh` / `/tools en` 实时切换）**：工具标签、首页、弹窗、`/session`、Diff 折叠与提示条统一跟随 `/tools` 切换，默认英文。
- **输入框**：默认显示 2 行高度（超长时自动增高），空输入时不显示框内占位提示文案。
- **裸词快捷退出**：直接输入 `exit` 或 `quit`（无需 `/` 前缀，不区分大小写）回车即可退出，包含其他词的普通句子不受影响。
- **默认免权限弹窗**：默认启动命令为 `agy acp --dangerously-skip-permissions`。
- **`/session` 会话列表**：仅展示当前目录会话，实时显示运行中状态与活动；绿色仅用于已完成未读（`Done`），普通已连接/空闲会话为灰色。
- **侧边栏 5h / 7d 配额用量**：用账号配额进度条（`used%` + 重置倒计时）替换原侧边栏 Todo/Context，基于 `agy usage --json` 后台异步拉取并本地缓存（每轮结束后 30s 冷却刷新、空闲 5 分钟轮询、点击或 `/usage` 手动刷新）。
- **底栏 Context 进度条与 `/compact` 即时刷新/摘要输出**：聊天窗口底栏右侧直接内嵌 12 格上下文进度条（`▰▰▰▰▰▱▱▱▱▱▱▱ 414k/1M(41.4%,Σ95%)`，窄屏自动退化为 6 格），点击可打开状态/压缩面板；`/compact` 结束后立即输出压缩后的上下文摘要到对话流并刷新进度条（标记 `~` 估算值，下一轮真实 `usage_update` 到达后自动校准为服务端精确值）。
- **宽屏无上限 + 左右分栏 Diff**：取消主栏 116 列硬上限（宽终端铺满主栏，仅留左右 2 列边距）；工具代码 Diff 直接采用左右双栏（左旧 `-` │ 右新 `+`）渲染并保留语法高亮与词级行内差异。
- **tmux 剪贴板**：在 `tmux` 内自动用 DCS passthrough 包裹 OSC 52，支持远程 SSH + tmux 复制到本地剪贴板。

## 编译（Linux 静态 musl）

```bash
CC_x86_64_unknown_linux_musl=musl-gcc cargo build --release --target x86_64-unknown-linux-musl
```

---

原项目：<https://github.com/jswysnemc/agy-tui> · 遵循 [AGPL-3.0-or-later](LICENSE) 开源许可。
