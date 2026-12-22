# Snap Desk 协作约定

适用于本仓库全部文件。Snap Desk 是独立 Git 仓库（`bitdan/snap-desk`），上级目录 `F:\project\leetcode` 的 Java / Python / 前端规则不适用于这里。

规则优先级：用户当前明确要求 > 本文件 > `UI-GUIDELINES.md`、`TECHNICAL.md` 等项目文档 > 外部 Skill 或通用习惯。

## 硬性规则（任何任务都先核对）

1. **不编译、不打包**：除非用户明确要求，不执行 `cargo build` / `cargo run` / `cargo test`、发布构建或打包；Rust 测试也会隐式编译，同样不跑。可以运行静态检查与脚本测试（见[验证](#验证)）。
2. **不跑基准**：`polish_matrix_benchmark` 等发布基准只在用户要求时运行。
3. **snap-core 不依赖界面**：`crates/snap-core` 不得引用 `gpui` 或任何窗口 / 事件循环。
4. **设置行不写说明小字**：`settings_window.rs` 的 `row(label, hint, control)` 中 `hint` 默认传 `None`（例外见[界面](#界面与快捷键)）。
5. **不用折叠**：设置与常用内容不用折叠、手风琴、展开按钮。
6. **`F1` 归截图**：其他全局功能不得占用 `F1`。
7. **`master` 只接受 PR**：不直接推送 `master`；发布标签推送后不移动、不覆盖。
8. **检查失败就修代码**：不删除检查、不加宽泛忽略规则。
9. **保留用户改动**：不覆盖、不回滚与任务无关的未提交改动。

## 按任务查阅

| 任务 | 先读 |
| --- | --- |
| 改任何界面（窗口、设置页、浮层） | [`UI-GUIDELINES.md`](UI-GUIDELINES.md) + 本文[界面与快捷键](#界面与快捷键) |
| 改功能行为、按键、界面文案 | 本文[用户文档](#用户文档) |
| 找模块、新增文件、接入 OCR / 翻译服务 | [`TECHNICAL.md`](TECHNICAL.md#代码组织) + 本文[代码组织](#代码组织) |
| 改官网 `docs/`（页面与 `docs/guide/` 使用指南） | 本文[官网页面](#官网页面)、[用户文档](#用户文档) |
| 改 `scripts/`、工作流、打包 | 本文[验证](#验证)、[构建](#构建) |
| 发版、写更新说明 | 本文[发版](#发版与更新说明) |
| 更新开发进度 | [`Snap_Desk_TODO.md`](Snap_Desk_TODO.md) + 本文[TODO 与交付](#todo-与交付) |

## 代码组织

| 路径 | 职责 |
| --- | --- |
| `apps/desktop-gpui/` | GPUI 桌面应用，主程序 `snap-desk-gpui`（打包时复制为 `snap-desk`）。按功能分文件：`capture*.rs`、`pins*.rs`、`clipboard*.rs`、`recording.rs`、`settings_*.rs` 等；`shell.rs` 负责启动组装与托盘 / 快捷键入口；`cli.rs` 对接命令行子命令；`theme.rs` 集中界面配色；`shelf.rs` 是顶部暂存架界面。图标与品牌图在 `assets/` |
| `apps/console-launcher/` | Windows 控制台启动器，安装包里复制为 `snap-desk.com`：让终端等待命令行子命令（`capture`、`ocr` 等）结束并取得退出码 |
| `crates/snap-core/` | 与界面无关的业务逻辑（含命令行子命令的解析与执行 `cli.rs`）；界面词典在 `i18n/`。`snap_core::shelf` 只保存暂存架的分类与卡片展示偏好，内容复用剪贴板历史 |
| `crates/snap-gpu/` | wgpu GPU 合成引擎，与录屏和界面无关 |
| `resources/` | 应用与打包共用资源：`icons/`、`licenses/`、macOS `Entitlements.plist` / `Info.plist`、`assets/` 下的下载与模型目录 |
| `tools/release-sign/` | 发布签名工具 |
| `VERSION` | 产品版本号的唯一来源 |
| `scripts/` | Node / Shell 脚本，测试与被测脚本同目录：`build/` 版本、打包与附件清单，`release/` 标签、签名与发布，`distribute/` 包管理器清单与官网数据，`ci/` 架构检查与 Linux 构建辅助 |
| `vendor/gpui-pre-windows/` | GPUI Windows 平台层补丁副本，改动见其中 `SNAP_DESK_PATCH.md` |
| `docs/` | 官网（GitHub Pages）；`docs/guide/` 是按功能分页的使用指南 |

规则：

- snap-core 需要通知界面或调用外壳能力时，由调用方以闭包或 trait 注入。
- 新文件先确定功能归属并复用已有实现；单功能代码不进入共享层，业务状态与交互不继续堆入应用入口（`main.rs` / `shell.rs`）。
- 跨功能直接引用能力所属模块；不通过复制代码、扩大可见性或全局兼容转发掩盖循环依赖。
- 移动文件时同步：Rust 模块声明、`include_str!` / `include_bytes!` 路径、脚本与工作流中的路径。不保留旧路径占位文件。

## 界面与快捷键

改界面前读 `UI-GUIDELINES.md`；外部设计 Skill 不覆盖项目界面约定。

**布局与文案**

- 紧凑桌面工具布局：直接展示操作与设置，不加宣传标语、大幅装饰、重复卡片。
- 用布局、视觉层级、间距和清晰的主操作表达用途；不加次要标签、说明段落、教学文字、每个区块下的帮助说明。
- 确需补充的信息用 info 图标 + tooltip，不常驻次要文字；提示入口可键盘访问并有可访问名称。
- 设置与常用内容不折叠，按标题、分隔线直接展示；内容多时拆成独立分类页。
- 去掉说明后，首次使用者仍要看得懂下一步点哪里、点了会怎样。清晰度下降时优先调整布局与按钮文案，而不是加回说明。

**设置行 `hint`**

- 新增或修改 `row(label, hint, control)` 时 `hint` 传 `None`。不写“这项做什么 / 怎么用 / 开关后的效果”（如“关闭时每次退出都清空截图历史”）。标签本身写清楚，填写格式放进输入框占位文字。
- `hint` 只允许两类内容：
  - 随状态变化的结果：检测中、已就绪、未找到组件、下载进度、被环境变量接管等；
  - 危险操作的后果提示。

**可访问性与危险操作**

- 保留必要的表单标签和读屏所需的可访问名称。
- 删除、支付、提交永久性变更等不可逆操作必须有清晰的后果提示，不能只放在 tooltip 里。

**行内编辑 vs 模态对话框**

| 场景 | 做法 |
| --- | --- |
| 修改当前页的单项设置（开关、下拉、单个输入框） | 行内直接生效 |
| 新增 / 编辑独立对象（服务、账号、规则等多字段表单，带保存 / 取消） | 模态对话框：画在设置窗口内的遮罩弹窗（参照 `settings_services.rs` 的 `service_dialog`），点遮罩或 Esc 关闭；不在列表行下展开表单 |

对话框标题写“添加 / 编辑 + 对象”；底部右侧依次为“取消”“主按钮”；取消或关闭不保存；保存失败保留已填内容供重试。

**快捷键**

- 截图默认 `F1`，其他全局功能避开它。
- 只在功能实现时注册快捷键，不预留占位。
- 新增或修改按键时同步 `docs/guide/shortcuts.md` 与对应功能页（见[用户文档](#用户文档)）。

## 官网页面

修改 `docs/` 下的 HTML / CSS 前，先查 Modern Web Guidance 的推荐写法再实现：

```powershell
npx.cmd -y modern-web-guidance@latest search "<2–5 词英文查询>"
npx.cmd -y modern-web-guidance@latest retrieve "<id>"
```

指南与 `UI-GUIDELINES.md` 或本文件冲突时以项目约定为准。

## 用户文档

`README.md` / `README.en.md` 与 `docs/guide/*.md` 面向用户，描述的是当前行为。

- 改了用户能看到或用到的东西（新功能、按键、按钮名称、默认值、平台限制），在同一 PR 里更新对应的 `docs/guide/` 页面；功能清单或快捷键总表变化时同步两份 README。
- 按键统一写进 `docs/guide/shortcuts.md`，功能页只写与该功能相关的部分。
- 界面文案改动时同步 `crates/snap-core/i18n/` 的英文词典；以中文为键，删掉不再使用的旧键。
- 只写用户操作与结果，不写实现细节；开发与集成信息放 `TECHNICAL.md`。

## 验证

| 改动类型 | 执行 |
| --- | --- |
| 源码组织或内嵌资源变化 | `npm run check:architecture`（snap-core 边界、Rust 内嵌资源路径） |
| `scripts/` 或工作流变化 | `npm test`（含架构检查与全部脚本测试） |
| Rust 逻辑变化 | 不编译；在最终回复中说明未编译验证，等用户决定 |

- 只跑与改动相关的最小验证；检查失败时修正问题，不删检查、不加宽泛忽略。
- 性能相关改动在 PR 中注明未跑基准，并提出可按需运行。

## 构建

仅在用户明确要求时执行：

| 命令 | 作用 |
| --- | --- |
| `npm run desktop:dev` | 调试模式运行应用（`cargo run -p snap-desk-gpui`） |
| `npm run desktop:package` | 发布构建 + cargo-packager 生成安装包 |
| `npm run desktop:standalone` | 生成独立 EXE |
| `npm run desktop:clean` | 清理桌面构建产物 |

- Cargo workspace 根是仓库根 `Cargo.toml`，统一复用根目录 `target/`，不按版本新建构建目录。
- 保留脚本中的 `--locked`。
- 构建前先从托盘退出正在运行的程序，否则可执行文件被占用。

## Git 与 PR

- 提交信息用英文 Conventional Commits，带作用域：`feat(updater): ...`、`fix(recording): ...`、`refactor(settings): ...`。破坏性变更用 `!`。
- 在功能分支开发（如 `feat/...`、`fix/...`），通过 PR 合入 `master`。
- PR 描述不加 “Generated with Claude Code” 一类的工具署名行。
- PR 合并后直接删除其本地与远端分支；删除前用 `git cherry master <branch>` 确认提交均已进入 `master`（全部为 `-`）。未合并 PR 的分支删除前须询问用户。

## 发版与更新说明

**版本号**

- 版本号只写在根目录 `VERSION`（一行 `X.Y.Z`，表示下一个要发布的版本），应用编译时内嵌，脚本与工作流都读它。`package.json` 与各 `Cargo.toml` 不记录产品版本。
- 正式版发布后，在下一个 PR 里顺带运行 `npm run version:bump` 并提交 `VERSION`（修订号加一），不单独提发版 PR；`VERSION` 已高于最新正式版时不再重复调高。只有用户要求进入新系列时才用 `npm run version:bump -- minor`（或 `major`、`X.Y.Z`）。

| 渠道 | 版本示例 | 来源 |
| --- | --- | --- |
| 正式版 | `0.4.18` | “发版”工作流 |
| 测试版 | `0.4.18-beta.2`（第几个测试版，自动递增） | “发版”工作流 |
| 分支测试包 | `0.4.18-alpha.57`（末尾为运行编号） | `test-build.yml` |
| 本机打包 | `0.4.18-dev` | `npm run desktop:package` / `desktop:standalone` |

**发版流程**

1. 确认要发布的改动都已合并到 `master`，且 `VERSION` 高于最新正式版。
2. 运行 Actions 的“发版”工作流（`publish.yml`），选测试版或正式版并填写更新内容；命令行为 `gh workflow run publish.yml -f channel=正式版 -f notes=<更新内容>`。
3. 工作流在 `master` 最新提交上创建附注标签并启动 `release.yml`，核对 Release、应用内更新说明与官网索引。

同一提交可先发测试版再发正式版；没有新提交时拒绝重复发测试版，`VERSION` 不高于已发布版本时拒绝发版。标签由工作流创建，不手动打标签。

**更新内容**

- 发版时填写面向用户的中文更新内容（网页输入框只有一行，多条用 `；` 分隔；经 `gh` 可传多行 Markdown），由工作流写入标签注释：相对上一已发布版本的功能变化、问题修复、必要的升级注意事项。不能只写版本号、提交哈希或固定资源说明。
- 标签注释是更新内容唯一来源：`scripts/release/release-notes.mjs` 由它生成 Releases 正文，再同步到 `updater.json` 的应用内更新说明。发布时核对三处一致，不能只在聊天中说明。
- Releases 正文只展示“更新内容”，不附固定下载与资源说明；自动生成的提交比较链接只作补充。缺少更新内容时在构建前停止发布。

**产物**

- Windows：NSIS 安装包 + 独立 EXE；macOS Apple 芯片：DMG + 应用更新包；Linux x64：AppImage + deb。
- 附件清单以 `scripts/build/release-assets.mjs` 为唯一来源，须与 `apps/desktop-gpui/src/updater.rs` 的平台、分发形式和后缀一致，各更新目标、签名和附件保持完整。
- 全部平台构建成功后才创建草稿；先上传全部产物与更新清单，再公开 Release。

**发布后修正**

- 已推送的标签不移动、不覆盖；需要修代码时合并修复并调高 `VERSION` 后重新发版。
- 只补充已发布版本的说明时，编辑对应 Release 正文，不重新构建、不改标签，并核对应用内说明是否需要同步。

## TODO 与交付

- `Snap_Desk_TODO.md` 只记录任务和完成状态；完成后勾选复选框。不追加验收步骤、命令、验证结果、实现过程或说明链接，也不把待验收项拆成 TODO。
- 未经明确要求不新增或扩充验收清单、测试说明等交付文档。
- 验证结果和未执行的原因只在最终回复里简述。

## 中文注释

项目兼顾 Rust 与桌面开发学习，注释用中文，重点解释“为什么、如何衔接”，不逐句翻译代码。

- 模块、关键结构体 / 字段、主要函数说明职责、流程和设计原因；模块与公开接口优先用 `//!`、`///`。
- 系统交互说明对应的用户操作及衔接方式。
- 不直观的所有权、异步、锁、资源释放写法解释当前用途。
- 坐标、DPI、并发、平台差异注明单位、前提与边界。
- 注释随实现同步更新。
