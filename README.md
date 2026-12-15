# agy-tui-costom

基于原项目 [jswysnemc/agy-tui](https://github.com/jswysnemc/agy-tui) 的个人定制版。

- **原项目（Upstream）**：<https://github.com/jswysnemc/agy-tui>
- **本仓库（Fork）**：<https://github.com/Swaggerzhan/agy-tui-costom>

本定制版围绕 OpenCode 习惯与远程 `tmux` 使用场景，做了以下改动。

## 核心改动一览

1. **默认免权限弹窗**：`--cmd` 与 Worker 默认后端命令硬编码为 `agy acp --dangerously-skip-permissions`，直接运行 `agy-tui` 即默认跳过交互式权限询问。
2. **快捷键对齐 OpenCode**：新增 `Ctrl+N` Leader 前缀、`Ctrl+U` / `Ctrl+D` 半页滚动、`Alt+K` / `Alt+J` / `Alt+U` 按用户消息跳转、`Ctrl+P` 命令面板以及按词移动光标，并禁用主时间线 `PgUp` / `PgDn`。
3. **`/session` 会话管理定制**（原 `/resume`）：
   - 命令改名为 `/session`（兼容 `/sessions`）。
   - 输入 `/session`（或补全菜单选中 `/session`）时按 `Tab` 直接打开会话列表（其他命令保持仅补全）。
   - 仅显示当前工作目录的会话，移除顶部目录范围过滤栏与 `Tab` 切换范围提示。
   - 卡片第二行实时展示运行中会话的当前活动（执行中的工具、后台任务、子代理、思考/生成中、排队数、等待输入等），并带旋转指示符。
   - **双击 `Ctrl+D` 删除会话**：高亮某会话后第 1 次按 `Ctrl+D` 标红提示二次确认（3 秒超时或按 `Esc`/移动光标取消），3 秒内第 2 次按 `Ctrl+D` 调用 `agy conversations clean --yes` 彻底删除；若删除的是当前前台会话，自动切到新空白会话。
4. **状态色语义收敛**：绿色圆点与 `[Done]` 标签仅专属给“后台已完成且未读（Done）”；普通已连接/空闲会话在 `/session` 与右侧边栏统一使用默认灰色，避免与已完成状态混淆。
5. **tmux 剪贴板透传**：检测到 `$TMUX` 环境变量时，自动使用 tmux DCS passthrough（`\x1bPtmux;\x1b...\x1b\\`）包裹 OSC 52，支持 `macOS (iTerm2) -> SSH -> Linux (tmux) -> agy-tui` 直接复制到本地剪贴板。

## 自定义快捷键

### Leader 前缀（`Ctrl+N`，2 秒超时）

| 快捷键 | 功能 | 原项目行为 |
| --- | --- | --- |
| `Ctrl+N` → `q` | 退出 `agy-tui` | 空输入框 `Ctrl+D` / 连按两次 `Ctrl+C` |
| `Ctrl+N` → `m` | 打开模型选择器 | 仅 `/model` |
| `Ctrl+N` → `l` | 输入框非空时清空输入；空时切到下一个 Worker | 无 |
| `Ctrl+N` → `h` | 切到上一个 Worker | 无 |
| `Ctrl+N` → `j` | 切到第一个 Worker | `Alt+1` |
| `Ctrl+N` → `k` | 从 Worker 返回父会话 | 无 |
| `Ctrl+N` → `Esc` / `Ctrl+N` | 取消 Leader 等待态 | — |

### 滚动与消息跳转

| 快捷键 | 功能 | 原项目行为 |
| --- | --- | --- |
| `Ctrl+U` / `Ctrl+D` | 正文半页向上 / 向下滚动 | 删到行首 / 退出或向前删字 |
| `PgUp` / `PgDn` | 主时间线禁用（弹窗与提问抽屉内保留） | 滚动 12 行 |
| `Home` / `End` | 滚到对话顶部 / 滚到底部并恢复自动跟随 | 行首 / 行尾（仅空框 `End` 滚底） |
| `Alt+K` / `Alt+J` | 跳到上一条 / 下一条用户消息 | 无 |
| `Alt+U` | 跳到最后一条用户消息 | 无 |

### 命令面板、输入编辑与 `/session`

| 快捷键 | 功能 | 原项目行为 |
| --- | --- | --- |
| `Ctrl+P` | 打开命令面板（本地 + ACP `/` 命令模糊检索） | 无 |
| `Alt+B` / `Alt+Left` / `Ctrl+Left` | 输入框按词向左移动 | 无 |
| `Alt+F` / `Alt+Right` / `Ctrl+Right` | 输入框按词向右移动 | 无 |
| `/session` + `Tab` | 补全选中 `/session` 时按 `Tab` 直接打开会话列表 | 仅补全文本 |
| `/session` 内 `Ctrl+D` × 2 | 二次确认并删除高亮会话（`Esc` 取消确认） | 无 |

> 其余快捷键沿用原项目：`Enter` 发送、`Shift/Alt/Ctrl+Enter` 与 `Ctrl+J` 换行、`Ctrl+C` / `Esc` 中断、`Ctrl+G` 外部编辑器、`Ctrl+O` 展开/折叠思考与工具详情、`Ctrl+K` 删到行尾、`Ctrl+A` / `Ctrl+E` 输入框首尾、`Delete` 向后删除、`Shift+Tab` 切换执行模式、`Ctrl+B` 切换侧边栏、`Ctrl+T` 展开/收起待办。

## 编译（Linux 静态 musl）

```bash
CC_x86_64_unknown_linux_musl=musl-gcc cargo build --release --target x86_64-unknown-linux-musl
# 产物：target/x86_64-unknown-linux-musl/release/agy-tui
```

## 开源许可

本仓库沿用原项目许可，遵循 [AGPL-3.0-or-later](LICENSE) 开源许可发布。
