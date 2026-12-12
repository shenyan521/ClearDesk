# ClearDesk 0.02

[下载 Windows x64 安装程序](https://github.com/shenyan521/ClearDesk/releases/latest/download/ClearDesk-0.02-windows-x64-setup.exe) · [版本记录](https://github.com/shenyan521/ClearDesk/releases)

基于 Rust、Win32、Direct2D 与 DirectComposition 的 Windows 桌面工具，支持快捷搜索、桌面整理、Dock、截图翻译与 OCR、剪贴板和外设电量。

## 快捷搜索

按 **Alt + 空格** 或双击 **Ctrl** 呼出搜索条，输入文件名、拼音或首字母。按 Tab 切换全部、应用、文件夹、文档和图片，按 ↑ / ↓ 选择，Enter 打开，Ctrl + Enter 打开所在目录，Esc 关闭。

在 **设置 → 常规 → 快捷搜索** 中录制组合键、关闭双击 Ctrl、选择宽度、每页条数和深浅色，或添加一个搜索目录。Alt + 空格会占用 Windows 窗口菜单快捷键，需要保留该菜单时请改键。

输入 `微信`、`weixin` 或 `wx` 都能找到微信。结果显示 Windows 图标，快捷方式标题隐藏 `.lnk`，下方保留完整路径。完整名称优先于前缀和其他部分匹配。匹配程度相同时，默认优先显示个人桌面和公共桌面上的项目。可在 **设置 → 常规 → 快捷搜索 → 搜索结果优先级** 改为「开始菜单优先」「应用优先」或「按名称匹配」。

默认搜索开始菜单、桌面、文档、下载和图片。每次打开时在后台读取目录，最多处理 10 万项，跳过隐藏、系统和重解析项。仅匹配名称，关闭后释放索引。

## 核心特性

- **桌面分区与图标接管**：原生 Direct2D/DirectComposition 栅栏分区，支持自动归类规则、标签页、折叠卷起、文件夹传送门与多显示器布局记忆。
- **原生 Dock**：8 个常用位优先展示手选分区，余位按使用频率和最近使用时间补齐。选择“自动选择”恢复自动排序。
- **截图与翻译**：`Ctrl+Alt+A` 框选后点击翻译，译文覆盖在原图对应位置。新配置优先 AI，已有翻译引擎选择继续有效。单独 OCR 仍可复制文字。
- **剪贴板**：`Ctrl+Alt+V` 呼出搜索、收藏与粘贴。“设置 → 剪贴板”直接管理快捷键、暂停、面板行为、历史保留和应用排除，无需打开第二个设置窗口。
- **外设电量**：在“设置 → 外设电量”放置卡片。内置 X-Battery 只读库，无需启动独立程序。正常每 180 秒、充电时每 60 秒刷新；空闲 30 秒后暂停周期读取。

布局快照只恢复分区布局。导入配置或恢复备份前，另存完整配置到 `backups/*-before-*.json`，可从备份列表恢复；恢复点不占每日备份名额。旧版小组件数据保留在配置中，不再启动其窗口及采集任务。

AI 客户端使用 [ClearDesk MCP](docs/MCP.md)。默认只读，桌面修改与交互截图需要分别启用。

## 构建

环境要求：Rustup（`rust-toolchain.toml`）、Visual Studio 2022 Build Tools（x64 MSVC）、Windows SDK 与 CMake 3.24+。

在 x64 Developer PowerShell 中执行：

```powershell
cargo build --locked --release -p pecofence -p pecofence-cli -p cleardesk-mcp
```

输出位于 Cargo 目标目录的 `release` 下。使用 Inno Setup 6 和 `scripts/make-installer.ps1 -LocalUnsigned -CapturePluginDir <插件目录>` 构建安装包。插件目录需包含 `ocr-runtime`、`ocr-models` 和 `translate`，具体文件见脚本中的清单。产品版本由 `VERSION` 指定，Cargo 使用对应的三段式版本 `0.0.2`。

## 清理构建产物

`target/`、`third_party/snowair/Native/x64/` 以及构建过程中生成的 `.obj`、`.pch`、`.lib`、`.pdb` 等文件是可再生成的中间产物，可在不保留构建缓存时删除；下次构建会重新生成。清理后本地源码目录约 78 MB，不包含这些构建缓存。清理前确认没有正在运行的构建任务。

`dist/` 中的安装包是发布产物，不属于上述构建缓存。分发或修改集成组件时，应继续随包保留适用的许可证、版权与必要声明。

## 目录结构

- `crates/app`：主程序入口、桌面分区、Dock、托盘与原生设置宿主（`crates/app/native-capture` 为截图 C++ 静态库入口）。
- `crates/core`：平台无关的数据模型、布局计算、规则引擎与配置持久化。
- `crates/platform`：Win32 / COM / Shell / HID / 监视器封装。
- `crates/render`：Direct2D / DirectComposition 绘制层。
- `crates/clipboard`：剪贴板功能适配层。
- `crates/ipc`、`crates/mcp`、`crates/cli`：命名管道协议及共享客户端、AI 的 stdio 入口、兼容维护工具。
- `third_party`：构建所需的集成源码、依赖和许可证文件。
