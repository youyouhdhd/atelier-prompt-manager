# ATELIER Prompt Manager

本地运行的系统提示词拼图管理工具，使用 Rust 单可执行文件内嵌离线 Web 工作台，面向多编码 Agent 的本地 Markdown 规则文件提供可视化拼装、跨端共用、安全解耦写盘与快照回滚。

## 核心特点

- 离线单二进制运行：前端静态资源通过 `rust-embed` 直接编译进可执行文件，双击即可在默认浏览器打开，无需 Node.js、Python 或互联网连接。
- 全局、Agent、项目三层管理：全局通用拼图可统一复用，各 Agent 用户级规则与项目级本地规则相互解耦，不破坏团队仓库既有规范。
- 实体凹凸拼图交互：支持整块拖拽重排、拖出左侧拆下、单块临时停用与恢复、多选标签一键跨 Agent 和跨项目共用、整体显示原地展开编辑及滚动位置记忆。
- 多重安全护栏：仅监听 `127.0.0.1` 环回地址并使用随机启动会话令牌；写盘前自动校验文件哈希并拦截外部改动冲突，保留初版冻结原件与写盘前自动快照；Git 项目自动将私有覆盖文件写入 `.git/info/exclude`，绝不修改团队 `.gitignore` 或团队原规则文件。

## 快速开始

### 方式一：直接下载 Release（推荐，Windows x64）

1. 前往本仓库右侧 [Releases](https://github.com/youyouhdhd/atelier-prompt-manager/releases) 页面，下载最新版的 `ATELIER-vX.Y.Z-windows-x64.zip` 或单文件 `ATELIER-vX.Y.Z.exe`。
2. 解压后双击 `ATELIER.exe`，工具会自动在系统默认浏览器中打开本地工作台。
3. 拼装并确认差异后点击保存写入磁盘，随后重启对应的编码 Agent 会话即可加载生效。

数据默认保存在 `%APPDATA%\atelier-prompt-manager`，工作台点击「退出」可保存草稿并停止本地服务。

### 方式二：从源码克隆编译

需要本地已安装 Rust（Edition 2024，建议 Rust 1.85 及以上）。

```powershell
git clone https://github.com/youyouhdhd/atelier-prompt-manager.git
cd atelier-prompt-manager
cargo test
cargo build --release
.\target\release\atelier-prompt-manager.exe
```

### 常用命令行参数

```powershell
# 手动在指定浏览器打开启动链接，不自动弹出浏览器
.\ATELIER.exe --no-open --print-launch-url

# 指定监听端口与独立数据目录
.\ATELIER.exe --port 8765 --data-dir "D:\atelier-data"

# 查看版本号
.\ATELIER.exe --version
```

## 内置 Agent 预设与解耦策略

工具内置 9 款常用编码 Agent 预设，并支持在工作台「自定义 Agent」中自由新增更多工具与自定义本地路径。

| Agent | 默认用户级路径 | 项目内本地规则路径 | 落盘隔离策略 |
| :--- | :--- | :--- | :--- |
| Codex CLI | `~/.codex/AGENTS.md` | `AGENTS.override.md` | 自动将仓库原 `AGENTS.md` 保留在顶部并写入 `.git/info/exclude` |
| Claude Code CLI | `~/.claude/CLAUDE.md` | `CLAUDE.local.md` | 与仓库原 `CLAUDE.md` 原生叠加并写入 `.git/info/exclude` |
| DeepSeek Harness | `~/.dsh/AGENTS.md` | `AGENTS.local.md` | 与仓库原 `AGENTS.md` 原生叠加并写入 `.git/info/exclude` |
| Antigravity | `~/.gemini/GEMINI.md` | `.agents/rules/local-prompts.md` | 独立规则目录并锁定顶部 YAML Frontmatter |
| Cursor | `~/.cursor/global_rules.md` | `.cursor/rules/local-prompts.mdc` | 独立规则目录并锁定顶部 YAML Frontmatter |
| Windsurf | `~/.codeium/windsurf/memories/global_rules.md` | `.windsurf/rules/local-prompts.md` | 独立规则目录并锁定顶部 YAML Frontmatter |
| OpenCode | `~/.config/opencode/AGENTS.md` | `AGENTS.md` | 受控区块保留手写内容 |
| Cline / Roo Code | 自定义用户规则路径 | 自定义项目规则路径 | 受控区块保留手写内容 |
| Gemini CLI | `~/.gemini/GEMINI.md` | `GEMINI.md` | 受控区块保留手写内容 |

说明：当前发行版在 Windows x64 环境下完成全流程测试与打包，Git 项目自动排除依赖环境 `PATH` 中可用的 `git.exe`。

## 安全与隐私设计

- 服务只绑定本机环回地址 `127.0.0.1`，不对外网或局域网开放。
- 每次启动生成独立会话令牌并校验请求来源，防止恶意网页跨站访问本地接口。
- 所有写盘路径均经过显式登记与边界校验，采用同目录临时文件原子替换写入，并保留初版冻结原件与回滚快照。

## License

本项目基于 [MIT License](LICENSE) 开源。
