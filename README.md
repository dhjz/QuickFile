# QuickFile · 速览文件（快捷桌面文件箱）

> A lightweight, pure CPU-rendered Windows desktop file shelf (~3 MB binary, <10 MB RAM, no WebView2) featuring grouped folders, global hotkeys, Explorer-style drag & drop, and a file staging tray.

**QuickFile（速览文件）** 是一款纯 CPU 渲染的轻量 Windows 桌面文件面板（单文件约 3MB、内存占用 < 10MB，无需 WebView2）。支持多文件夹分组悬浮展示、列表/图标双视图、全局热键呼出与开机自启，并提供与资源管理器一致的拖拽、多选、右键菜单及底部文件暂存区。

- GitHub 仓库：<https://github.com/dhjz/QuickFile>
- Releases 下载：<https://github.com/dhjz/QuickFile/releases>
- 介绍页源码：[web/index.html](web/index.html)

## 界面预览

| 图标视图与底部暂存区 | 列表视图与右键菜单 | 设置面板 |
| :---: | :---: | :---: |
| <img src="web/imgs/app1.png" width="260" alt="图标视图与底部暂存区"> | <img src="web/imgs/app2.png" width="260" alt="列表视图与右键菜单"> | <img src="web/imgs/app3.png" width="260" alt="设置面板"> |

## 功能

- **窗口**：默认 400×600，最小 200×300，不透明（可在设置里调回透明）；层级（置顶 / 普通 / 桌面底层）、整数像素字体大小（10~24px）、窗口整体边距（`padding`）均可配；无边框，四边可拖动调整大小；拖动位置记忆；右上角关闭按钮隐藏到托盘。
- **呼出与开机自启**：双击左右 Alt 或配置里写的组合键（默认 `alt+q`）全局显示/隐藏；托盘左键双击切换，右键菜单有显示/隐藏、设置、刷新、退出；再次双击 exe 恢复到上次显示状态。设置面板支持「开机自启」开关，读写当前用户注册表 `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run`（键名 `QuickFile`），取消勾选即删除该注册表项。
- **文件夹**：首次启动自动添加桌面目录；顶部一行集中放「返回上层 / 刷新 / 添加文件夹 / 切换视图 / 设置 / 关闭」。每个条目支持别名(数量)、悬停标题显示全路径、排序字段/顺序、资源管理器中打开、上移/下移、移除；双击子目录进入，点「返回上层」回到根目录；路径失效自动跳过不显示。可选显示文件夹总大小（递归统计，5 秒缓存）。
- **排序**：修改时间 / 名称 / 类型 / 大小，均支持正序倒序，默认修改时间倒序。
- **文件列表**：只列当前目录第一层；双击子目录进入下一层；隐藏/系统文件可配（默认显示）。支持列表 / 图标两种显示模式，图标模式悬停显示完整路径、修改时间和大小。
- **文件暂存区**：面板底部提供文件暂存区，仅保存文件路径快链（不复制文件本身），支持拖入/右键加入、拖出、移除与清空。
- **交互与冲突处理**：列表模式和图标模式均支持 Ctrl/Shift 多选；定时刷新不打断选择；双击文件用 `ShellExecute` 走系统默认关联；`Ctrl+C` 复制文件本身（`CF_HDROP`，可粘贴到资源管理器），`Ctrl+Shift+C` 复制文件路径文本；外部文件可拖进窗口复制到当前目录，同名时弹出粘贴冲突处理窗口（覆盖 / 跳过 / 自动重命名）；`F2` 重命名、`Delete` 删回收站、`F5` 刷新；文件可直接拖出到浏览器上传框等外部窗口（OLE `DoDragDrop`）。
- **右键菜单与外部工具**：自绘右键菜单，内置打开 / 打开文件位置 / 复制文件 / 复制路径 / 重命名 / 删除到回收站 / 刷新 / 暂存区等动作；配置 `notepadpp` / `bandizip` 路径后支持「用 Notepad++ 打开」、Bandizip 压缩与自动解压；`config.toml` 的 `[[menu]]` 可追加自定义命令（如 `code %1`）。
- **图标**：默认调用 Windows 资源管理器系统图标（按扩展名或具体文件缓存），也可在设置中关闭以使用内置矢量图标。
- **刷新**：FS 监听（Win32 `FindFirstChangeNotification`）+ 每秒兜底轮询 + 手动 F5 / 按钮。
- **显示记忆**：列表 / 图标模式切换、窗口位置、文件夹列表及暂存区均写入 `config.json`，下次打开沿用；图标 item 宽度可用 `icon_item_width` 配。

## 配置

`config.toml` 放 exe 同目录，没有就照模板生成（详细注释见 [config/config.toml](config/config.toml)）：

```toml
title = "速览文件"
width = 400
height = 600
min_width = 200
min_height = 300
opacity = 1.0
z_order = "topmost"        # topmost / normal / bottom
resize_edges = true
font_size = 13             # 10~24 整数像素
padding = 8                # 窗口整体边距 1~24
view_mode = "list"         # 首次默认；之后以 config.json 记住的为准
icon_item_width = 82       # 图标模式 item 宽度 48~200
show_folder_size = false   # 文件夹标题显示总大小
hotkey_toggle = "alt+q"    # 全局显示/隐藏快捷键
relaunch = "restore"       # restore / show
auto_refresh = true
show_hidden = true
system_icons = true        # 使用 Windows 资源管理器文件图标
notepadpp = "E:\\Program Files\\Notepad++\\notepad++.exe"
bandizip = "E:\\Program Files (x86)\\BindZip\\Bandizip.exe"

[[menu]]
label = "用 VS Code 打开"
command = "code %1"
```

运行时的窗口位置、文件夹列表、排序、暂存区等写同目录 `config.json`，界面里增删/拖动自动保存，不用手改。异常写 `app.log`。

开机自启不保存在 `config.toml` / `config.json`，而是以 Windows 注册表为准：

```text
HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run
  └─ QuickFile = "<exe 完整路径>"
```

## 自己编译

需要 Rust 1.89+。

```powershell
# Windows 本机
.\build.bat
cargo test
```

```bash
# 交叉编译（Linux / WSL）
cargo install cargo-xwin --version 0.19.2 --locked
./build.sh        # dist/QuickFile.zip：单文件 exe + config.toml
./build.sh gnu    # 或 mingw 路线
cargo test        # 本机单测
```

## 目录

```text
files-cpui/
├── Cargo.toml / build.rs / build.bat / build.sh
├── config/config.toml      配置模板
├── icons/                  应用图标资源
├── src/
│   ├── main.rs             入口、单实例、崩溃日志
│   ├── app.rs              UI + 事件循环（文件夹管理 / 文件表 / 暂存区 / 设置 / 右键菜单）
│   ├── win.rs              Win32：双击 Alt、托盘、剪贴板、OLE 拖出、系统图标、注册表自启、层级/透明度、边缘缩放、目录监听
│   ├── fs.rs               文件扫描 + 排序（纯逻辑，可测）
│   ├── settings.rs         config.json 运行时状态
│   ├── config.rs           config.toml 解析
│   ├── hotkey.rs           快捷键字符串解析
│   └── log.rs              日志
```

## 致谢

- [CPUI](https://github.com/DEEIX-AI/cpui)：本项目基于 CPUI 纯 CPU 渲染 UI 框架构建。

## 插件系统（`--features plugins`）

支持通过 Cargo Feature 按需启用插件：打包纯净版时零额外依赖、零体积与内存开销；打包插件版时内置独立插件模块，托盘右键菜单会自动展示各插件的显隐开关与当前版本号。

### 已内置插件

- **天气卡片（`plugins/weather`）**：桌面右上角透明天气与时钟小组件，基于 `cpui::Offscreen` + 单线程 `D3D11 / DXGI / DirectComposition` 渲染，挂载在桌面壁纸上方、桌面图标下方，不响应 `Win+D`，支持鼠标穿透与工作集内存自动裁剪（日常约 ~8 MB）。

### 配置与数据目录

- **插件配置**：exe 同目录 `config-plugins.toml`（模板见 `config/config-plugins.toml`），按 `[weather]` 等分段隔离，修改后重启生效；可将 `enabled = false` 关闭对应插件。
- **运行数据**：`app.log`、`config.json`、`weather-cache.json` 等运行期生成文件统一存放在 exe 同目录的 `data/` 子目录下，保持主目录整洁。

### 插件版打包（`build.bat`）

运行 `build.bat`（或传参 `build.bat 1|2|9`）可按版本号（读取 `Cargo.toml` 的 `version`）输出压缩包到 `dist/`：
- `1`：纯净版 → `dist/QuickFile.<version>.win_x64.zip`（`QuickFile.exe` + `config.toml`）
- `2`：插件版 → `dist/QuickFile_plugins.<version>.win_x64.zip`（`QuickFile.exe` + `config.toml` + `config-plugins.toml`）
- `9`：同时打包以上两个版本

### 扩展新插件

1. 在 `plugins/<name>/` 下实现插件逻辑，并在 `src/plugins.rs` 的 `start_all()` 中注册 `PluginEntry { label, toggle, stop }`；
2. 在 `Cargo.toml` 中为新插件声明可选 feature 并加入 `plugins = [...]` 聚合列表；
3. 在 `config/config-plugins.toml` 中新增 `[<name>]` 配置段即可。

## 软件更新与自动发版

### 应用内更新

- 在**托盘右键菜单**或**设置面板**点击「检查更新」，仅在手动触发时联网检查。
- 依据编译特性自动匹配纯净版（`QuickFile.<version>.win_x64.zip`）或插件版（`QuickFile_plugins.<version>.win_x64.zip`），从 GitHub Releases 下载并校验解压后自动覆盖重启（保留 `data/` 下的 `config.json` 与日志）。
- 可在「设置 → 更新镜像」或 `config.toml` 的 `update_mirror` 中切换加速镜像（默认 `https://x.199311.xyz/`，备选 `https://proxy.vvvv.ee/`、`https://gh-proxy.org/`、`https://cdn.gh-proxy.org/`，留空则直连 GitHub）。

### 自动发版操作示例（GitHub Actions）

仓库已配置 [.github/workflows/release.yml](.github/workflows/release.yml)，推送版本 Tag 后会自动在 `windows-latest` 上跑单测、双版本构建打包、生成 `latest.json` 并发布到 GitHub Releases：

```powershell
# 1. 修改 Cargo.toml 中的 version（例如改为 1.0.3），提交并推送
git add -A
git commit -m "release v1.0.3"
git push

# 2. 创建带更新说明的 Tag 并推送（Tag 版本须与 Cargo.toml 一致）
git tag -a v1.0.3 -m "更新说明内容"
git push origin v1.0.3
```

> 也可直接在 GitHub 仓库 **Actions → Release QuickFile → Run workflow** 手动触发；本机通过 `build_qf.bat 9` 打包时同样会自动在 `dist/` 下生成 `latest.json`。
