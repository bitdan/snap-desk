# Snap Desk 技术说明

[返回使用说明](README.md) · [开发进度](Snap_Desk_TODO.md) · [协作规则](AGENTS.md)

本文面向开发与集成人员，记录接口适配、模型边界、资源与凭据处理、开发构建和模块结构。功能清单、下载和日常操作见 [README](README.md)。

## 技术栈

- Rust + [GPUI](https://www.gpui.rs/)：桌面窗口与界面、截图 / 录屏、系统集成与后台服务调用，界面直接用 GPU 渲染，不依赖 WebView。
- 与界面无关的业务核心（设置、标注、剪贴板、识别、更新等）在 `crates/snap-core`，应用外壳在 `apps/desktop-gpui`。
- 分发平台：Windows x64（功能完整）、macOS Apple 芯片与 Linux x64（预览，平台专属能力以回退实现或“暂不支持”提示占位）；适配进度见 [TODO](Snap_Desk_TODO.md)。

## OCR 接入

| 状态 | 引擎 / 服务 | 类型 | 当前接入范围 |
| --- | --- | --- | --- |
| ✅ | PaddleOCR · PP-OCRv6 | 离线 | 本地模型按需安装，CPU 推理 |
| ✅ | Windows OCR | 离线 | Windows.Media.Ocr；使用已安装的系统 OCR 语言包 |
| ✅ | [OCR.space](https://ocr.space/ocrapi) | 在线 API | API Key；支持引擎 1 / 2 / 3，具体权限以账号为准；大截图自动压缩至 1 MB 内 |
| ✅ | [PaddleOCR 官方异步接口](https://ai.baidu.com/ai-doc/AISTUDIO/fml7mozw5) | 在线 API | AI Studio Token；PP-OCRv6、PaddleOCR-VL-1.6、PP-StructureV3，兼容 PP-OCRv5 |
| ✅ | [PaddleOCR 同步接口](https://ai.baidu.com/ai-doc/AISTUDIO/Kmfl2ycs0) | 在线 API / 本机 API | 自定义完整 `/ocr` 地址；通用 OCR 产线，模型由服务端决定 |
| ✅ | [Groq Vision](https://console.groq.com/docs/vision) | 在线 API | 图片输入模型；与 Groq 文本翻译模型分别配置 |
| ✅ | [DeepSeek 图像理解](https://api-docs.deepseek.com/zh-cn/guides/vision/) | 在线 API | `deepseek-flash`；Chat Completions 的 `image_url` 内联截图，返回文字，不提供定位框 |
| ✅ | 自定义兼容视觉模型 | 在线 API / 本机 API | 兼容 Chat Completions 图片输入，并明确启用图片能力 |

OCR 路由只调用已保存的引擎，不因本地失败自动回退到在线服务。启用在线 OCR 后，识别操作直接上传选区图片，不再逐次弹出上传确认。

Paddle API 地址下拉框提供 **官方异步接口（推荐）** 与 **同步接口（自定义地址）**。官方异步地址为 `https://paddleocr.aistudio-app.com/api/v2/ocr/jobs`；应用上传截图、轮询任务并读取 JSONL 文本结果，最多等待两分钟，不重复上传，也不下载结果中的可视化图片。在线 OCR 当前不提供定位框，图片翻译按行序把译文铺满整张图。

[OCR.space 免费规则](https://ocr.space/ocrapi)：1 MB/文件、25,000 次/月、500 次/日/IP；[官方 FAQ](https://ocr.space/faq)允许商业项目使用，免费版无可用性保证。[PaddleOCR 配额规则](https://ai.baidu.com/ai-doc/AISTUDIO/Xmjclapam)规定每用户、每模型每天 20,000 页；免费云端服务的商用授权尚未从公开条款确认，不能从本地开源许可推导。服务规则可能调整，以账号及官方页面为准。

## 翻译接入

| 状态 | 引擎 / 服务 | 类型 | 当前接入范围 |
| --- | --- | --- | --- |
| ✅ | DeepL API Free / Pro | 在线 API | 官方 `/v2/translate`；使用 API Key |
| ✅ | Microsoft Azure Translator | 在线 API | 官方 Translator v3 `/translate`（全局、`api-apc/eur/nam` 地理区域、Azure 中国或资源自定义域名）；`Ocp-Apim-Subscription-Key` 鉴权，区域资源加 `Ocp-Apim-Subscription-Region`；区域保存在服务的 `model` 字段 |
| ✅ | Groq | 在线 API | 兼容 Chat Completions 的文本模型，内置地址预设 |
| ✅ | [DeepSeek](https://api-docs.deepseek.com/zh-cn/) | 在线 API | 内置 `https://api.deepseek.com/chat/completions` 与 `deepseek-flash`，复用兼容协议的批量文本翻译 |
| ✅ | OpenAI | 在线 API | 兼容 Chat Completions 的文本翻译，模型 ID 自行配置 |
| ✅ | Ollama 等本机兼容服务 | 本机 API | 通过 `/v1/chat/completions` 接入；不代表已适配各平台的原生专用协议 |
| ✅ | 自定义兼容文本模型 | 在线 API / 本机 API | 配置完整接口地址、模型 ID 与所需凭据 |

翻译只走服务管理中添加的服务（离线的 CTranslate2 引擎已移除，最后一版见标签 `archive/offline-translation`）；在线文本翻译只发送待翻译文字，不直接接收截图文件；只有用户开启“由大模型直接识别截图”（默认关闭，所选服务须支持图片）时，截图 / 贴图翻译才上传图片，由大模型返回译文和 0～1000 的相对坐标（`providers/image.rs`），再按原图像素找出的文字行校准位置（`text_lines.rs`，找不到文字行时沿用模型坐标），不经过 OCR，失败时也不改用 OCR。截图翻译在截图浮层内完成：所选 OCR 识别选区，按段落翻译后把译文作为一组可编辑标注画回原位（底色遮盖原文，放不下的行舍去）；贴图翻译在识别工作区内就地翻译；从翻译窗口发起的截图仍把原文交回翻译窗口。

## 服务配置与凭据

DeepSeek 可在 OCR、翻译或服务管理中选择预设；服务管理保存的同一连接可分别用于 OCR 和翻译。密钥从 [DeepSeek 开放平台](https://platform.deepseek.com/api_keys) 获取。模型能力以[官方更新日志](https://api-docs.deepseek.com/zh-cn/updates/)为准；预设使用支持图片输入的 `deepseek-flash`，修改为其他模型时须同步核对图片能力。

服务目录维护连接、协议、地址、模型和图片能力，OCR 与翻译分别绑定已保存连接。菜单中“当前使用”根据已生效配置显示，保存失败不会把正在编辑的草稿标成当前配置。已有连接替代同供应商的添加预设，多账号 / 多模型连接仍各自保留。

- 文本模型与视觉模型分别配置；兼容文本协议不表示模型支持图片输入。
- 系统凭据按连接与服务地址隔离；更改地址不会把旧地址的密钥发送给新地址。
- 凭据存入系统凭据库：Windows 凭据管理器、macOS 钥匙串、Linux Secret Service（没有密钥环服务时报错，不降级写文件）；配置导出只携带非敏感字段。实现见 [ai_credentials.rs](crates/snap-core/src/recognition/ai_credentials.rs)。
- 当前使用 API Key / Token；官方凭据页面入口只打开服务商页面，不等同于 OAuth 授权。
- 已保存的自定义同步地址保持原值；选择新的官方异步地址不会自动迁移旧凭据。
- 本地 OCR / 翻译资源按需下载或导入，进行校验并支持空闲回收。

实现入口：

| 职责 | 文件 |
| --- | --- |
| 服务管理界面 | [settings_services.rs](apps/desktop-gpui/src/settings_services.rs)（服务预设在 [settings_recognition.rs](apps/desktop-gpui/src/settings_recognition.rs)） |
| 服务目录、配置与凭据操作 | [services.rs](crates/snap-core/src/recognition/services.rs) |
| OCR 引擎选择 | [recognition/mod.rs](crates/snap-core/src/recognition/mod.rs) |
| 在线 OCR 适配 | [online_ocr.rs](crates/snap-core/src/recognition/online_ocr.rs) |
| Paddle 异步任务与结果解析 | [paddle_ocr.rs](crates/snap-core/src/recognition/paddle_ocr.rs) |
| 在线文本翻译 | [providers/](crates/snap-core/src/recognition/providers/) |
| 截图 / 贴图原地翻译 | [inline_translate.rs](apps/desktop-gpui/src/inline_translate.rs) |

## 命令行

主程序带两个可写进脚本的子命令，不打开界面、不经单实例转交，在当前进程里完成后退出：

```text
snap-desk capture [-o <文件>|-] [--region X,Y,W,H] [--primary] [--cursor]
snap-desk ocr [<图片>|-] [--region X,Y,W,H] [--primary] [--json] [--merge-lines|--keep-lines]
snap-desk help
```

- `--region` 为全局物理像素，主屏左上角为 0,0；macOS 只截鼠标所在屏（`--primary` 为主屏）。
- 解析与执行在 [snap-core/src/cli.rs](crates/snap-core/src/cli.rs)，控制台对接与退出码在 [apps/desktop-gpui/src/cli.rs](apps/desktop-gpui/src/cli.rs)。
- `--action <名称>` 与子命令不同：它让已运行的应用打开对应界面，用于把系统快捷键绑定到截图等动作（Wayland 无法注册全局快捷键时）。
- Windows 的主程序是窗口程序，终端不会等它结束；安装包另带 `snap-desk.com`（[apps/console-launcher](apps/console-launcher/)），在终端里输入 `snap-desk` 时优先命中它，由它启动主程序、转发输出并返回退出码。

用户用法见[常见问题](docs/guide/faq.md#cli)。

## 本地开发

需要 Rust（stable）；发版脚本与测试另需 Node.js 22，没有 npm 依赖。

```bash
git clone https://github.com/bitdan/snap-desk.git
cd snap-desk
cargo run -p snap-desk-gpui
```

- `cargo test --workspace --locked`：snap-core、应用与签名工具的单元测试。
- `npm test`：snap-core 边界与内嵌资源检查（`check:architecture`），以及打包、签名、版本等脚本测试。
- `npm run desktop:dev`：以调试模式运行应用，程序在 `target/debug/snap-desk-gpui`（Windows 为 `.exe`）。
- `npm run desktop:package`：构建发布版并用 cargo-packager 生成安装包；构建前从托盘退出旧程序。
- `npm run desktop:standalone`：只构建发布版并生成 Windows 独立 EXE（`target/release/snap-desk-v<版本>-windows-x64-standalone.exe`），不生成安装包，也不需要 cargo-packager；其他平台只构建主程序。构建前同样从托盘退出旧程序。
- `npm run desktop:clean`：清理 `target/`。

Linux 另需截图库的系统依赖，Debian / Ubuntu 可执行 `bash scripts/ci/install-linux-deps.sh`。

### 发布与分发

| 平台 | 打包产物 | 在线更新目标 |
| --- | --- | --- |
| Windows x64 | NSIS 安装包、独立 EXE | `windows-x86_64-nsis`、`windows-x86_64-standalone` |
| macOS Apple 芯片 | DMG、`.app.tar.gz` 更新包 | `darwin-aarch64-app` |
| Linux x64 | AppImage、deb | `linux-x86_64-appimage`（deb 不在应用内更新） |

- 附件清单集中在 `scripts/build/release-assets.mjs`：打包格式、统一文件名、签名范围和更新清单都由它派生；增删平台或分发形式时同步 `apps/desktop-gpui/src/updater.rs` 的平台、分发形式与文件后缀。
- 安装包由 [cargo-packager](https://github.com/crabnebula-dev/cargo-packager) 生成（`scripts/build/package-gpui.mjs`，需先 `cargo install cargo-packager --version 0.11.8 --locked`），产物在 `target/release/packages/`；macOS 的 `.app.tar.gz` 由该脚本压缩 `.app` 得到。Windows 安装包默认装到当前用户目录，不需要管理员权限，也不再检查 WebView2。
- 更新签名由 `tools/release-sign`（minisign）生成，可信注释写入 `version:<版本>`，客户端据此拒绝版本不符的包；私钥经 `SNAP_DESK_SIGNING_PRIVATE_KEY`（及可选的 `SNAP_DESK_SIGNING_PRIVATE_KEY_PASSWORD`）传入，CI 中取自 `TAURI_SIGNING_PRIVATE_KEY` Secret，公钥为随仓库提交的 `resources/updater.pub`，所有构建编译时内嵌；发布流水线在构建前检查公私钥是否成对。
- 发布流水线分三段：校验标签 / 更新说明 / 签名配置 → 三个平台各自测试、打包并上传附件 → 汇总签名、生成 `updater.json` 并公开。任一平台失败都不会创建 Release。
- 检查更新不依赖 GitHub API 限额（未认证每个 IP 每小时 60 次）：Pages 部署时 `scripts/distribute/update-channels.mjs` 按全部已公开的应用发布生成 `updates/stable.json` 与 `updates/preview.json`（测试版渠道取全部版本中最新的一个），正式版与测试版公开后都会重新部署。客户端（`crates/snap-core/src/updates.rs`）依次读取官网索引、正式版的 `releases/latest/download/updater.json` 及其镜像，全部失败才回退到 API 发布列表。索引只给版本号，清单地址按版本固定拼出，签名照常校验。
- macOS 使用固定的自签名证书签名（`.github/actions/macos-signing`，证书由 `scripts/release/macos-signing-cert.sh` 生成一次：公钥 `resources/macos-signing.pem` 随仓库提交，`.p12` 与密码存入 `MACOS_SIGNING_CERTIFICATE` / `MACOS_SIGNING_CERTIFICATE_PASSWORD` secrets），签名身份跨版本不变，“屏幕录制”等系统授权在更新后仍然有效；未经公证，首次打开仍需在系统设置中放行。未配置 secrets 时回退到临时签名（ad-hoc），每次构建签名都会变化，更新后需重新授权。ONNX Runtime 不提供 Intel Mac 预编译库，因此不构建 macOS x64。
- Linux 在 Ubuntu 22.04 上构建，生成的程序与 AppImage 内置库最高要求 glibc 2.35（发布流水线用 `scripts/ci/check-glibc.sh` 检查），可在 Ubuntu 22.04 及同期以后的发行版运行；截图依赖 X11，Wayland 会话会给出提示。

- AppImage 由 linuxdeploy 把主程序依赖的系统库一并打包；deb 依赖系统安装的库，因此小得多。
- 正式版公开后，`distribute.yml` 把安装描述推送到包管理器（测试版不分发）；清单由 `scripts/distribute/distribution.mjs` 按附件实际哈希生成，也可 `gh workflow run distribute.yml -f tag=v<版本>` 补发。对应 secret 未配置的渠道会跳过：
  - 终端安装脚本先读取官网的 `install/downloads.tsv`，失败时改读 tap 的副本。官网由 `pages.yml` 构建部署：构建前 `scripts/distribute/site-downloads.mjs` 按最新正式版 Release 附件的 SHA-256 生成 `docs/_data/downloads.json`（不提交到仓库），发布流水线结束后自动重新部署。tap 的 `downloads.tsv` / `downloads.json` 由分发流水线从实际发布附件生成，与 Scoop、Homebrew 清单一起推送。
  - Scoop（独立 EXE）与 Homebrew Cask（DMG）共用 tap 仓库 `bitdan/homebrew-snap-desk`（`bucket/`、`Casks/`），需 `TAP_TOKEN`。安装：`scoop bucket add snap-desk https://github.com/bitdan/homebrew-snap-desk`、`brew install --cask bitdan/snap-desk/snap-desk`。
  - WinGet（NSIS 安装包，`bitdan.SnapDesk`）由 wingetcreate 向 `microsoft/winget-pkgs` 提 PR，需 `WINGET_TOKEN`（classic PAT，`public_repo`），合并要等社区审核。
  - AUR `snap-desk-bin`（解包 deb），需 `AUR_SSH_PRIVATE_KEY`，且包名需先在 AUR 网站登录账号后由首次推送创建。

### 持续集成

- `ci.yml`：推送到 `master` 和 PR 时，在 Windows、macOS、Linux 三个平台运行 snap-core 边界与内嵌资源检查（`check:architecture`）和 `cargo test --workspace`；非 Windows 的平台分支只在这里被编译。只改 `*.md`、`docs/`、`LICENSE` 或打包脚本（`scripts/` 下的 `.mjs`、`package.json`、`package-lock.json`）或 `VERSION`的提交不触发它。
- `scripts.yml`：只在 `scripts/` 下的 `.mjs`、`VERSION`、`tools/`、`resources/updater.pub`、`package.json`、`package-lock.json`、`Cargo.lock` 变化时运行 `npm test` 中的脚本测试；纯 Rust 改动不触发。
- 手动工作流：`check-secrets.yml` 实际验证发布用 secrets 是否可用（配置或轮换令牌后运行一次）；`recover-release.yml` 按标签恢复已有的 Release 草稿，恢复后需手动运行一次 `pages.yml` 更新官网索引。
- 提交信息以 `chore(release):` 开头、只改版本号的提交跳过测试，随后推送的标签会在发布流水线里运行同一套测试。
- 测试包（`test-build.yml`）为任意分支构建安装包，不发布 Release、不签名、不生成更新清单：在 Actions 中手动运行并选择平台（`gh workflow run test-build.yml --ref <分支> -f platform=windows|macos|linux|all`），或给 PR 加 `test-build`（全部平台）/ `mac-build`（仅 macOS）标签。安装包作为 Actions 附件保留 7 天；版本号为 `<VERSION>-alpha.<运行编号>`，低于同一版本的测试版和正式版，因此测试包能在线更新到之后发布的版本；macOS 与正式版使用同一张自签名证书。

版本号写在根目录的 `VERSION`（一行 `X.Y.Z`，表示下一个要发布的版本），应用编译时用 `include_str!` 内嵌，直接 `cargo run` 或 `cargo build` 就是这个版本。测试版、测试包和本机打包由 `scripts/build/version.mjs` 加上渠道后缀，经环境变量 `SNAP_DESK_VERSION` 编译进程序并写入安装包，不改写仓库文件。各 crate 的包版本固定为 `0.0.0`，调高版本不会改动 `Cargo.lock`。`npm run version:bump` 把修订号加一，也可传 `minor`、`major` 或 `X.Y.Z`。

发版在 Actions 运行“发版”工作流（`publish.yml`）：选择渠道、填写更新内容，`scripts/release/create-release-tag.mjs` 在 `master` 上创建附注标签并启动 `release.yml`。标签注释同步到 Releases 和更新清单，缺少内容时停止发布。规则见 [AGENTS.md](AGENTS.md#发版与更新说明)。

## 代码组织

```text
Cargo.toml             # workspace 根；Cargo.lock 与 target/ 在仓库根目录
apps/desktop-gpui/     # 桌面应用（主程序 snap-desk-gpui，打包时复制为 snap-desk）
  src/shell.rs         # 启动组装、托盘、全局快捷键（single_instance.rs 单实例转发）
  src/cli.rs           # 命令行子命令的控制台对接与退出码
  src/theme.rs         # 界面配色：浅色 / 深色调色板、设置窗口配色、截图浮层的深色标签（hud）
  src/toast.rs · logging.rs · drag_out.rs  # 角落提示、日志、拖出文件
  src/capture*.rs · selection.rs · magnifier.rs · countdown.rs  # 截图浮层（capture_grab 拍屏、capture_size 尺寸面板、capture_output 导出、capture_history 截图历史、capture_session 会话状态、capture_probe 悬停探测、capture_input 鼠标键盘、capture_view 绘制）、取色放大镜、延时倒计时
  src/scroll.rs · scroll_result.rs · recording.rs  # 滚动截图与结果窗口、录屏
  src/annotate*.rs · live_annotate.rs  # 标注（annotate_layers 预览图层、annotate_toolbar 工具栏）
  src/pins*.rs · native.rs             # 桌面贴图（pins_live 画中画、pins_menu 右键菜单、pins_toolbar 标注工具栏、pins_text 选择文字、pins_input 鼠标键盘、pins_view 绘制）与平台窗口能力
  src/polish_window.rs · polish_export.rs  # 录屏编辑窗口（录后编辑）与导出进度
  src/clipboard*.rs · shelf.rs         # 剪贴板历史与顶部暂存架
  src/recognition*.rs · translation_window.rs · inline_translate.rs  # 识别工作区、二维码 / 条形码、翻译窗口与截图 / 贴图原地翻译
  src/settings_*.rs    # 设置窗口（settings_window.rs 外壳与共用控件，其余为各分类页）
  src/updater.rs       # 在线更新（portable.ps1 为独立 EXE 的替换脚本）
  assets/              # 界面图标（Lucide）与服务商品牌图
apps/console-launcher/ # Windows 控制台启动器 snap-desk.com：让终端等待命令行子命令并取得退出码
crates/snap-gpu/       # wgpu GPU 合成引擎，与录屏和界面无关
crates/snap-core/      # 与界面无关的业务核心
  src/capture/         # 桌面采集与窗口/控件候选（Windows、macOS、Linux X11/Wayland）、选区合成；画中画来源（live_windows.rs 的 DWM 缩略图、live_macos.rs 的 ScreenCaptureKit 流，区域取帧复用 recording/capture）
  src/settings/        # 设置模型、校验、落盘与快捷键事务
  src/scroll/          # 滚动截图：采集、稳定检测、匹配、拼接与锚点恢复
  src/annotations/     # 标注编辑、样式偏好与光栅化（annotations.rs 为入口）
  src/diagnostics/     # 详细日志（脱敏）、运行环境快照与诊断包
  src/cli.rs           # 命令行子命令（capture / ocr）的解析与执行
  src/recognition/     # 服务目录、OCR、贴图文字层（选择文字）、翻译与凭据
  src/clipboard/       # 历史模型、分类、SQLite 仓库与 Windows 图片剪贴板（copied_file 复制时附带的文件）
  src/network.rs       # 在线 OCR、翻译、资源下载与更新共用的出站代理；本机与内网直连
  src/recording/       # 录屏采集、编码与输入事件；美化录制的光标轨道与美化导出（polish/：自动缩放、镜头、光标重画与外框合成）
  src/pins/            # 贴图布局、像素预算、缩放步进、变换、图片文件解码与文字贴图
  src/updates/         # 更新清单、下载与签名校验
  src/export.rs · annotations.rs · text_image.rs  # 导出、标注渲染与文字转图片
  src/auto_save.rs · history_store.rs · save_dialog.rs · trash.rs · drag.rs  # 自动保存与清理、截图 / 贴图历史存储、保存对话框、回收站、拖出到其他应用
  src/paths.rs · resources.rs · autostart.rs · i18n.rs  # 数据目录、下载资源（OCR 模型、运行库、字体）、开机启动与界面文案
  src/platform.rs · desktop_support.rs · winrt.rs · x11.rs · wayland_probe.rs · macos.rs  # 平台设施
  i18n/                # 界面与原生文案的英文词典
  tests/fixtures/      # 测试字体
resources/             # 图标、随附许可证、macOS Entitlements / Info.plist、下载与模型目录（assets/）
tools/release-sign/    # 发布工具：在线更新包的 minisign 签名
VERSION                # 产品版本号（下一个要发布的版本）
scripts/               # 脚本，测试与被测脚本同目录
  build/               # 版本、打包、附件清单、Rust 环境与清理
  release/             # 发版标签、更新说明、签名、更新清单与公开 Release；macOS 签名证书生成
  distribute/          # 包管理器清单、官网下载清单与更新渠道索引
  ci/                  # snap-core 边界与内嵌资源检查、Linux 构建辅助
```

core 不依赖 GPUI（`check:architecture` 检查），需要外壳能力时由调用方以闭包或 trait 注入。设置文件沿用旧版的位置与格式；开发时可用环境变量 `SNAP_DESK_SETTINGS` 指向另一份设置，与已安装的版本同时运行。

协作规则见 [AGENTS.md](AGENTS.md)，开发进度见 [TODO](Snap_Desk_TODO.md)。
