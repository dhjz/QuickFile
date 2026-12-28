# QuickFile · 速览文件（快捷桌面文件箱）

> A lightweight, pure CPU-rendered Windows desktop file shelf (~3 MB binary, <10 MB RAM, no WebView2) featuring grouped folders, global hotkeys, Explorer-style drag & drop, and a file staging tray.

**QuickFile（速览文件）** 是一款纯 CPU 渲染的轻量 Windows 桌面文件面板（单文件约 3MB、内存占用 < 10MB，无需 WebView2）。支持多文件夹分组悬浮展示、列表/图标双视图、全局热键呼出与开机自启，并提供与资源管理器一致的拖拽、多选、右键菜单及底部文件暂存区。

- GitHub 仓库：<https://github.com/dhjz/QuickFile>
- Releases 下载：<https://github.com/dhjz/QuickFile/releases>
- 介绍页源码：[web/index.html](web/index.html)

## 界面预览

| 图标视图与底部暂存区 | 列表视图与右键菜单 | 设置面板 | 截图与长截图工具栏 | 历史剪贴板 |
| :---: | :---: | :---: | :---: | :---: |
| <img src="web/imgs/app1.png" width="260" alt="图标视图与底部暂存区"> | <img src="web/imgs/app2.png" width="260" alt="列表视图与右键菜单"> | <img src="web/imgs/app3.png" width="260" alt="设置面板"> | <img src="web/imgs/app4.jpg" width="260" alt="截图与长截图工具栏"> | <img src="web/imgs/app5.png" width="260" alt="历史剪贴板"> |

## 功能

- **窗口与主题**：默认 400×600，最小 200×300，不透明（可在设置里调回透明）；支持浅色 / 深色外观主题（`light` / `dark`）、层级（置顶 / 普通 / 桌面底层）、整数像素字体大小（10~24px）、窗口整体边距（`padding`）均可配；无边框，四边可拖动调整大小；拖动位置记忆；右上角关闭按钮隐藏到托盘。
- **呼出与开机自启**：双击左右 Alt 或配置里写的组合键（默认 `alt+q`）全局显示/隐藏；托盘左键双击切换，右键菜单有显示/隐藏、悬浮球开关、固定悬浮球开关（固定后不能拖动悬浮球，仅可点击）、开机自启开关、设置、刷新、检查更新、退出；再次双击 exe 恢复到上次显示状态。设置面板支持「开机自启」开关，读写当前用户注册表 `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run`（键名 `QuickFile`），取消勾选即删除该注册表项。
- **文件夹与快速新建**：首次启动自动添加桌面目录；顶部一行集中放「返回上层 / 刷新 / 添加文件夹 / 切换视图 / 设置 / 关闭」。每个条目支持别名(数量)、悬停标题显示全路径、排序字段/顺序、快速新建（文件夹、空白文件、`.txt` / `.md` / `.html` / `.js` / `.css` / `.go`，以及最小可用 `.docx` / `.xlsx` 文档）、资源管理器中打开、PowerShell 中打开、上移/下移、移除；双击子目录进入，点「返回上层」回到根目录；路径失效自动跳过不显示。可选显示文件夹总大小（递归统计，5 秒缓存）。
- **排序**：修改时间 / 名称 / 类型 / 大小，均支持正序倒序，默认修改时间倒序。
- **文件列表**：只列当前目录第一层；双击子目录进入下一层；隐藏/系统文件可配（默认显示）。支持列表 / 图标两种显示模式，图标模式悬停显示完整路径、修改时间和大小。
- **文件暂存区**：面板底部提供文件暂存区，仅保存文件路径快链（不复制文件本身），支持拖入/右键加入、拖出、移除与清空。
- **快捷入口与桌面悬浮球**：暂存区旁提供「快捷」常用文件/文件夹列表（支持添加、点击直达、右键移除与清空），并支持独立快捷弹出窗口（默认全局热键 `alt+1` 呼出）；桌面默认提供可拖拽的半透明悬浮球（默认 30px、40% 透明度），左键点击切换主窗口、右键在鼠标位置呼出快捷窗（悬浮球右键底部默认带「固定悬浮球」、已启用插件开关（含快捷键提示）、运行中的 HTTP 服务管理（查看详情 / 停止所有服务）、「一键息屏」「息屏并锁屏」与「退出」；`Alt+1` 呼出则保持精简列表），可在设置面板调整开关、直径、颜色与透明度。**拖放文件/目录/文本到悬浮球**或按下**选区菜单热键（默认 `alt+2`，设置面板可改、留空禁用）**均可呼出工具菜单（热键模式在鼠标位置弹出，关闭 DWM 开关动画）：
  - **分场景读取**：资源管理器（含 Win11 多标签）/ 桌面通过 COM 静默读取选中文件；QuickFile 主窗口直接读取内部选中项；其他应用在释放修饰键后模拟 `Ctrl+C`（期间屏蔽剪贴板历史，读取后自动恢复原剪贴板）；无选区时回退读取当前剪贴板（文件优先，其次文本），剪贴板为空则不弹出。
  - **来源预览与键盘交互**：菜单顶部带来源前缀简短预览（`选区 · ...`、`剪贴板 · ...`、`已选 N 项 · ...`、`剪贴板 N 项 · ...`）；支持固定全局序号直达（不因隐藏项重排）、`↑`/`↓` 循环切换与 `Enter` 执行；悬停仅在鼠标真实移动超过 `3px` 时生效（`alt+space` 万能输入面板同步修复并关闭 DWM 显示/隐藏动画）。
  - **文本工具（固定序号 `1`–`a`）**：`1` 百度搜索、`2` GitHub 搜索（`> 200` 字符隐藏）、`3` 翻译文本（`> translate_max_chars` 隐藏，需启用 `plugin-input`）、`4` 颜色预览、`5` 时间戳转换、`6` Base64 解码、`7` Base64 编码、`8` URL 解码、`9` URL 编码、`a` 生成二维码（`9`/`a` 在 `> 1000` 字符时隐藏），以及无快捷键的 `字符 · 非空白 / 总数`。
  - **文件/目录工具（固定序号 `b`–`h`）**：`b` 查询占用进程、`c` 查询程序端口（`.exe`）、`d` 计算 MD5 / SHA-256、`e` 识别图片二维码、`f` OCR 识别文字（需启用 `plugin-shot` 并配置 OCR）、`g` 开启局域网 HTTP 静态服务（自动分配端口并生成扫码二维码）、`h` 复制完整路径（多选换行分隔）。
- **历史剪贴板**：主窗口顶栏提供剪贴板按钮（默认全局热键 `alt+v` 呼出独立弹出窗口），记录文本剪贴板历史（上限最高 500 条、可配），支持搜索过滤、分页浏览（30 条/页）、置顶、删除与清空，并内置 10/13 位 Unix 时间戳转本地时间、颜色值预览、Base64 编码/解码、生成二维码与字符统计；采用 Deflate 压缩存储在 `data/clipboard.bin`。
- **桌面与资源管理器增强**：可在设置面板按需开启「单屏返回桌面」（默认热键 `alt+d`，仅最小化/还原鼠标所在屏幕的普通应用窗口）和「系统资源管理器空白处双击返回上一级」（仅在资源管理器前台时按需挂载鼠标钩子，不含桌面与文件对话框）。
- **交互与冲突处理**：列表模式和图标模式均支持 Ctrl/Shift 多选；定时刷新不打断选择；双击文件用 `ShellExecute` 走系统默认关联；`Ctrl+C` 复制文件本身（`CF_HDROP`，可粘贴到资源管理器），`Ctrl+X` 剪切文件（粘贴时移动，支持与资源管理器互剪贴），`Ctrl+Shift+C` 复制文件路径文本；外部文件可拖进窗口复制到当前目录，同名时弹出粘贴冲突处理窗口（覆盖 / 跳过 / 自动重命名）；`F2` 重命名、`Delete` 删回收站、`F5` 刷新；文件可直接拖出到浏览器上传框等外部窗口（OLE `DoDragDrop`）。
- **右键菜单与外部工具**：自绘右键菜单，内置打开 / 打开文件位置 / 复制文件 / 剪切文件 / 复制路径 / 重命名 / 删除到回收站 / 刷新 / 暂存区等动作；配置 `notepadpp` / `bandizip` 路径后支持「用 Notepad++ 打开」、Bandizip 压缩与自动解压；`config.toml` 的 `[[menu]]` 可追加自定义命令（如 `code %1`）。
- **图标**：默认调用 Windows 资源管理器系统图标（按扩展名或具体文件缓存），也可在设置中关闭以使用内置矢量图标。
- **刷新**：FS 监听（Win32 `FindFirstChangeNotification`）+ 每秒兜底轮询 + 手动 F5 / 按钮。
- **显示记忆**：列表 / 图标模式切换、外观主题、窗口位置与尺寸、悬浮球位置/样式、快捷键、文件夹列表、快捷项及暂存区均写入 `data/config.json`，下次打开沿用；图标 item 宽度可用 `icon_item_width` 配。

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
theme = "light"            # 外观主题：light / dark
view_mode = "list"         # 首次默认；之后以 data/config.json 记住的为准
icon_item_width = 82       # 图标模式 item 宽度 48~200
icon_single_line_title = false  # 图标模式单行标题（只显示一行，超出省略）
show_folder_size = false   # 文件夹标题显示总大小
hotkey_toggle = "alt+q"    # 全局显示/隐藏快捷键
relaunch = "restore"       # restore / show
auto_refresh = true
show_hidden = true
system_icons = true        # 使用 Windows 资源管理器文件图标
notepadpp = "E:\\Program Files\\Notepad++\\notepad++.exe"
bandizip = "E:\\Program Files (x86)\\BindZip\\Bandizip.exe"
update_mirror = "https://x.199311.xyz/"

[[menu]]
label = "用 VS Code 打开"
command = "code %1"
```

运行时的窗口位置、文件夹列表、排序、暂存区、快捷项、悬浮球及桌面增强开关等写同目录 `data/config.json`，界面里增删/拖动自动保存，不用手改。异常写 `data/app.log`。

开机自启不保存在 `config.toml` / `data/config.json`，而是以 Windows 注册表为准：

```text
HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run
  └─ QuickFile = "<exe 完整路径>"
```

### 配置文件字段变更记录

> 维护约定：每次新增、修改、删除 `config.toml` 或 `config-plugins.toml` 的配置字段时，**必须**在下表追加一条记录，写明日期、配置文件、配置项及默认值/说明；发版前检查本表是否已同步更新。
>
> 应用内更新会保留本地已有的 `config.toml` / `config-plugins.toml`，因此旧配置缺失新字段时不会报错，解析器会使用程序内置默认值；此表用于让用户知道新版本新增或调整了哪些字段，便于手动对照补充。

| 日期 | 配置文件 | 变更 | 配置项 | 默认值 / 说明 |
| ---- | -------- | ---- | ------ | ------------- |
| 2026-12-20 | `config.toml`、`config-plugins.toml` | 初始基线 | `config.toml`：`title`、`width`、`height`、`min_width`、`min_height`、`opacity`、`z_order`、`resize_edges`、`font_size`、`padding`、`theme`、`view_mode`、`icon_item_width`、`icon_single_line_title`、`show_folder_size`、`hotkey_toggle`、`relaunch`、`auto_refresh`、`show_hidden`、`system_icons`、`notepadpp`、`bandizip`、`update_mirror`、`[[menu]]`（`label`、`command`）；`config-plugins.toml`：`[weather]`：`enabled`、`theme`、`title`、`places`、`latitudes`、`longitudes`、`weather_cache_minutes`、`show_clock`、`margin`、`card_width`、`cache_file`、`api_timeout_secs`；`[mail]`：`enabled`、`theme`、`title`、`hotkey`、`hotkey_auto_wait`、`poll_interval_secs`、`wait_interval_secs`、`wait_timeout_secs`、`auto_copy`、`show_on_code`、`topmost`、`margin`、`card_width`、`custom_patterns`；`[[mail.accounts]]`：`name`、`enabled`、`imap_host`、`imap_port`、`username`、`password`、`mailbox`、`sender_filter`、`subject_filter`、`custom_patterns` | 当前全部字段以 [config/config.toml](config/config.toml) 与 [config/config-plugins.toml](config/config-plugins.toml) 模板为准；缺失字段回退程序内置默认值 |
| 2026-12-25 | `config-plugins.toml` | 新增 | `[shot]`：`enabled`、`hotkey`、`save_dir`、`auto_scroll_step`、`max_height` | 截图与滚动长截图插件配置；默认 `enabled = true`、`hotkey = "alt+shift+a"`、`save_dir = "~/Desktop"`、`auto_scroll_step = 5`、`max_height = 24000` |
| 2026-12-25 | `config-plugins.toml` | 新增 | `[shot]`：`save_format`、`save_as_dir` | 默认保存格式（`png` / `jpg_92` / `jpg_85` / `jpg_80` / `jpg_75`，默认 `"png"`）；`save_as_dir` 记住上次「另存为」目录（留空回退 `save_dir`） |
| 2026-12-25 | `config-plugins.toml` | 修改 | `[shot]`：`hotkey` | 默认截图热键从 `"alt+shift+a"` 调整为 `"alt+shift+s"` |
| 2026-12-25 | `config-plugins.toml` | 新增 | `[shot]`：`manual_low_match_limit` | 手动滚动连续未对齐容错次数（超过后自动接续新位置），范围 `1-20`，默认 `6` |
| 2026-12-27 | `config-plugins.toml` | 新增 | `[shot]`：`ocr_api_key_bd`、`ocr_secret_key_bd` | 百度 OCR 凭据，两项均填写才启用截图/长图 OCR 按钮与快捷键 `O`；默认空字符串（不启用） |
| 2026-12-27 | `config.toml` | 新增 | `bottom_volume_bar` | 屏幕底部音量条触发高度（物理像素），默认 `0`（关闭），范围 `0~200`；光标位于当前显示器底部该高度内时滚轮调节系统音量 |

## 自己编译

需要 Rust 1.89+。

```powershell
# Windows 本机（0=调试运行，1=纯净版，2=插件版，9=双版本打包）
.\build_qf.bat
.\build_qf.bat 9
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
QuickFile/
├── Cargo.toml / build.rs / build_qf.bat / build.sh
├── .github/workflows/release.yml   GitHub Actions 自动构建发布
├── config/
│   ├── config.toml                 主程序配置模板
│   └── config-plugins.toml         插件配置模板
├── icons/                          应用图标资源
├── plugins/                        可选内置插件（--features plugins）
│   ├── weather/                    桌面透明天气与时钟卡片
│   ├── mail/                       邮箱验证码自动提取浮窗（IMAP + TLS）
│   └── shot/                       区域截图、滚动长截图、二维码识别与百度 OCR（ocr.rs）
└── src/
    ├── main.rs                     入口、单实例、崩溃日志
    ├── app.rs                      UI + 事件循环（文件夹 / 文件表 / 暂存区 / 快捷窗 / 剪贴板 / 悬浮球工具 / 设置 / 右键菜单）
    ├── clipboard.rs                文本剪贴板历史（Deflate 压缩持久化、置顶、分页、编码/二维码/时间戳/颜色工具）
    ├── ball_tools.rs               悬浮球拖放工具（MD5/SHA-256、占用进程、程序端口、图片二维码识别）
    ├── http_server.rs              局域网 HTTP 静态文件服务（多服务管理与目录浏览）
    ├── win.rs                      Win32：热键、悬浮球、托盘、剪贴板、OLE 拖出、系统图标、自启、目录监听
    ├── fs.rs                       文件扫描 + 排序（纯逻辑，可测）
    ├── create.rs                   快速新建文件/文件夹与最小 OOXML（.docx / .xlsx）生成
    ├── monitor_desktop.rs          单屏「显示桌面 / 还原窗口」
    ├── explorer_up.rs              系统资源管理器空白处双击返回上一级与选中文件 COM 读取
    ├── plugins.rs                  插件注册与生命周期管理
    ├── updater.rs                  应用内检查更新与校验解压重启
    ├── settings.rs                 data/config.json 运行时状态
    ├── config.rs                   config.toml 解析与 data/ 目录管理
    ├── hotkey.rs                   快捷键字符串解析
    └── log.rs                      日志
```

## 致谢

- [CPUI](https://github.com/DEEIX-AI/cpui)：本项目基于 CPUI 纯 CPU 渲染 UI 框架构建。

## 插件系统（`--features plugins`）

支持通过 Cargo Feature 按需启用插件：打包纯净版时零额外依赖、零体积与内存开销；打包插件版时内置独立插件模块，托盘右键菜单会自动展示各插件的显隐开关与当前版本号。

### 已内置插件

- **天气卡片（`plugins/weather`）**：桌面右上角透明天气与时钟小组件，基于 `cpui::Offscreen` + 单线程 `D3D11 / DXGI / DirectComposition` 渲染，挂载在桌面壁纸上方、桌面图标下方，不响应 `Win+D`，支持鼠标穿透与工作集内存自动裁剪（日常约 ~8 MB）。
- **邮箱验证码（`plugins/mail`）**：基于  IMAP + TLS 的邮箱验证码自动提取浮窗，支持多邮箱账号（`[[mail.accounts]]`）、后台定时轮询与「等码」高频轮询、发件人/主题过滤、自定义正则及中英文上下文多码消歧；收到新验证码后自动复制到剪贴板并弹出展示，支持全局快捷键（默认 `alt+r`）呼出并自动开始等码。后台轮询常驻但**浮窗未显示时不创建渲染资源**，首次显示时才初始化 `cpui::Offscreen` + `D3D11 / DXGI / DirectComposition`，隐藏或关闭后立即释放并裁剪工作集。
- **截图与滚动长截图（`plugins/shot`）**：基于 Win32 + WIC + `cpui::Offscreen`（二维码识别引入可选依赖 `rqrr`），默认全局热键 `alt+shift+s`（主窗口顶栏相机按钮、托盘与悬浮球右键菜单也可触发，菜单自动显示当前热键）。支持双屏随鼠标自动切换、DWM 顶层窗口自动吸附、8 向边角微调、`A` 全选、`R` 恢复上次选区、双击选区/预览直接复制剪贴板；框选前提供**取色放大镜面板**（15×15 像素网格、十字准星、HEX / RGB / 坐标，按 `C` 复制色值）；工具栏提供**标注工具**（矩形、箭头、马赛克打码，`Ctrl+Z` 撤销）、**延时截图**（3 秒 / 5 秒）、**二维码识别**（`Q`，预览窗同样支持）及可选**百度 OCR 文字识别**（`O`，配置 `ocr_api_key_bd` / `ocr_secret_key_bd` 后启用，高精度→标准版自动降级、按月额度缓存、可编辑弹窗支持合并行/空行处理/删列表符/去首尾空格/全半角标点转换/还原/字数统计）。滚动长截图提供**自动滚动**（`S`，按选区高度自适应步长、抗远程桌面压缩微噪与动态 sticky 头尾屏蔽、`Space` 暂停/继续、`Enter` 完成、`Esc` 取消、管理员窗口自动检测切手动）和**手动滚动**（`M`，支持可配置的 `manual_low_match_limit` 未对齐容错后自动接续）；长图采用双缓冲预缩放预览窗，零闪屏浏览。工具栏仅对有快捷键的按钮显示简短快捷键 tooltip，「另存为」改为文字按钮「另存」以避免遮挡；支持 **`png`、`jpg_92`、`jpg_85`、`jpg_80`、`jpg_75`** 格式下拉切换与「保存 / 另存」（记忆上次目录，Toast 显示图片体积），关闭后立即释放全屏 DIB 与离屏面板并裁剪工作集。

### 配置与数据目录

- **插件配置**：exe 同目录 `config-plugins.toml`（模板见 [config/config-plugins.toml](config/config-plugins.toml)），按 `[weather]`、`[mail]` 等分段隔离，修改后重启生效；可将 `enabled = false` 关闭对应插件：

```toml
[weather]
enabled = true
theme = "light"                # light / dark
title = "Weather"
places = ["渝北", "万州"]
latitudes = [29.72365, 30.81601]
longitudes = [106.62382, 108.37407]
weather_cache_minutes = 120
show_clock = true
margin = 16
card_width = 200
cache_file = "weather-cache.json"
api_timeout_secs = 30

[mail]
enabled = true
theme = "light"                # light / dark
title = "邮箱验证码"
hotkey = "alt+r"               # 全局快捷键（显示/隐藏浮窗，留空则不注册）
hotkey_auto_wait = true        # 通过快捷键呼出浮窗时自动开始「等码」
poll_interval_secs = 15        # 定时后台轮询间隔（秒）；0 表示仅手动触发
wait_interval_secs = 3         # 「等码」高频轮询间隔（秒）
wait_timeout_secs = 120        # 「等码」超时（秒）
auto_copy = true               # 收到新验证码自动复制到剪贴板
show_on_code = true            # 收到新验证码自动弹出浮窗
topmost = true
margin = 16
card_width = 280
custom_patterns = []           # 全局自定义验证码正则（优先取第一个捕获组）

[[mail.accounts]]              # 支持配置多个邮箱账号
name = "QQ邮箱"
enabled = true
imap_host = "imap.qq.com"
imap_port = 993
username = "your_qq@qq.com"
password = "your_imap_auth_code"
mailbox = "INBOX"
sender_filter = []             # 可选：发件人关键词过滤
subject_filter = []            # 可选：主题关键词过滤
custom_patterns = []           # 可选：账号级自定义验证码正则

[shot]
enabled = true
hotkey = "alt+shift+s"         # 全局快捷键（进入框选，留空则不注册）
save_dir = "~/Desktop"         # 点击「保存」时的输出目录（支持 ~ 与环境变量）
save_as_dir = ""               # 记住上次「另存为」选择的目录（留空则回退 save_dir）
save_format = "png"            # 默认保存格式：png / jpg_92 / jpg_85 / jpg_80 / jpg_75
auto_scroll_step = 5           # 自动滚动最大滚轮格数（实际按选区高度自适应）
max_height = 40000             # 滚动长图最大高度（像素，2000-50000）
manual_low_match_limit = 6     # 手动滚动连续未对齐容错次数（超过后自动接续）
ocr_api_key_bd = ""            # 百度 OCR API Key（留空则不启用 OCR）
ocr_secret_key_bd = ""         # 百度 OCR Secret Key（留空则不启用 OCR）
```

- **运行数据**：`app.log`、`config.json`、`weather-cache.json` 等运行期生成文件统一存放在 exe 同目录的 `data/` 子目录下，保持主目录整洁。

### 插件版打包（`build_qf.bat`）

运行 `build_qf.bat`（或传参 `build_qf.bat 0|1|2|9`）可按版本号（读取 `Cargo.toml` 的 `version`）输出压缩包到 `dist/`：
- `0`：编译并运行 debug 版
- `1`：纯净版 → `dist/QuickFile.<version>.win_x64.zip`（`QuickFile.exe` + `config.toml`）
- `2`：插件版 → `dist/QuickFile.<version>.plugins.win_x64.zip`（`QuickFile.exe` + `config.toml` + `config-plugins.toml`）
- `9`：同时打包以上两个版本并生成 `latest.json`

### 扩展新插件

1. 在 `plugins/<name>/` 下实现插件逻辑，并在 `src/plugins.rs` 的 `start_all()` 中注册 `PluginEntry { label, toggle, stop }`；
2. 在 `Cargo.toml` 中为新插件声明可选 feature 并加入 `plugins = [...]` 聚合列表；
3. 在 `config/config-plugins.toml` 中新增 `[<name>]` 配置段即可。

### 插件开发规范（性能与内存）

插件分为「后台任务」和「可选界面渲染」两部分，**后台任务常驻，渲染资源按需创建、隐藏即释放**：

1. **遵守 `enabled = false`**：配置关闭时入口直接返回 `None`，不创建线程、窗口、网络连接或任何渲染资源。
2. **后台与渲染分离**：轮询、监听、校验等后台工作放在独立线程/消息循环中；即使浮窗从未显示或已经隐藏，后台任务也必须照常运行（例如邮箱插件的定时轮询、等码、自动复制和 `show_on_code` 自动弹出）。
3. **渲染资源懒加载**：不要在插件启动时创建 `cpui::Offscreen`、`Context`、窗口、`D3D11 / DXGI / DirectComposition` 表面或字体缓存；等首次真正需要显示界面时再创建。
4. **隐藏/关闭即释放**：浮窗隐藏或关闭时销毁窗口并 `drop` 渲染资源（`Offscreen`、`Context`、D3D/DComp 对象），不要保留后台渲染或定时 `frame/present`；必要时调用 `IDXGIDevice3::Trim()` / `SetProcessWorkingSetSize(GetCurrentProcess(), -1, -1)` 收缩进程工作集。可参考 `plugins/mail/win.rs` 的 `MailView` / `show_view` / `hide_view` 实现。
5. **隐藏时仍处理事件**：界面隐藏时消息线程也要消费后台事件并更新状态（如 `app.drain_events()`），确保后台线程的唤醒能触发自动弹出、状态更新等逻辑；只跳过绘制和呈现。
6. **定时器按需启停**：仅显示期间启动重绘/动画定时器，隐藏时 `KillTimer`，避免空转唤醒和后台 CPU 占用。
7. **缓存与轮询有边界**：网络轮询间隔、缓存文件大小/条数、日志输出要可配置或有上限，避免长时间运行内存持续增长；无窗口时不保留整帧像素缓冲。
8. **自测内存**：分别检查「启动后未显示」「显示后」「隐藏后」三种状态的进程工作集与提交大小，确认未显示/隐藏状态不会长期持有渲染资源。

## 软件更新与自动发版

### 应用内更新

- 在**托盘右键菜单**或**设置面板**点击「检查更新」，仅在手动触发时联网检查；有新版本时弹窗展示更新说明与最新提交信息（`commit`）。
- 依据编译特性自动匹配纯净版（`QuickFile.<version>.win_x64.zip`）或插件版（`QuickFile.<version>.plugins.win_x64.zip`），从 GitHub Releases 下载并校验解压后自动覆盖重启（保留本地 `config.toml` / `config-plugins.toml` 以及 `data/` 下的 `config.json` 与日志；本地缺失配置时才写入更新包里的默认模板）。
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
