# StoneheartRust 本地整合说明

本分支在 **StonehearthRustRe 0.1.14** 的基础上保存本地功能补丁、项目自有的 UI 文案与整合说明。原版《石炉》媒体资源及原版词典内容以及编译出的 `exe`/`dll` 不进入 Git；克隆后请自备合法拥有的《石炉》安装或资源目录，按下文完成构建。已有完整本地整合目录时可直接使用本地媒体模式运行。

## 版本来源

- Rust 源码：`StonehearthRustRe` **0.1.14**，对应提交 `adb6eee`（`chezhou9413/StonehearthRustRe` 的 `main`）。
- 本地优先改动：`crates/sh_assets/src/paths.rs`（命令行显式覆盖优先；存在 `assets/base/data/rigs` 时优先本目录媒体，其次才用环境变量、`asset_paths.json` 和 Steam 自动发现）。
- 本地保留改动：逐体素拾取（正常植株只按实际体素命中，不再把整格根部地面当点击范围）、采集框选平面限制、矿层信息框、Alt+滚轮单格调整挖掘选区、Mailbox 呈现、树木碰撞体收缩等。
- 植株碰撞修正：移植/播种物品的摆放占地、阻挡与朝向改为沿用落地植株编译出的四向碰撞范围；树苗、灌木等 7 种植株在摆放时即显示与落地后一致的占地。
- 运行文件：不入 Git，由同版本源码构建后生成客户端、服务端、核心 DLL、枪手 DLL 和补丁工具。
- 原版玩法定义：`assets/core/definitions/` 下的 `stonehearth.zip`、`rayyas_children.zip`、`northern_alliance.zip`，共 4,829 个 JSON 条目。
- 原版媒体资源：从自备的《石炉》安装中取 `mods\stonehearth.smod`、`rayyas_children.smod`、`northern_alliance.smod` 逐文件对照后，整合到本地的 `assets/base`（不入 Git）；详细结果见 [`docs/原版资源整合报告.md`](docs/原版资源整合报告.md)。

## 目录布局

```text
StoneheartRust/
├─ Cargo.toml / crates/ / ModSDK/ ...       # Rust 源码与工具
├─ assets/
│  ├─ core/                                  # 核心玩法模组（sh_core）
│  │  ├─ manifest.json
│  │  ├─ data/                               # 核心 JSON 定义
│  │  ├─ definitions/                        # 三个原版 JSON 定义包
│  │  └─ bin/sh_core.dll                     # 核心玩法 DLL
│  └─ base/                                  # 原版媒体目录（本地准备，约 1.45 GB）
│     ├─ data/                               # 模型、动画、特效、音效、地形等
│     ├─ entities/                           # 实体模型与图标
│     ├─ jobs/                               # 职业模型与图标
│     ├─ ui/                                 # 原版界面图片、字体、声明页
│     ├─ locales/                            # 原版英文 + 完整简体中文翻译 + 项目 UI 覆盖
│     └─ data/kingdoms/
│        ├─ rayyas_children/                 # Rayya's Children 媒体
│        └─ northern_alliance/               # Northern Alliance 媒体
├─ mods/                                     # 玩家模组目录（本地，不入 Git）
├─ StonehearthRustRe.exe                     # 0.1.14 客户端
├─ sh_server.exe                             # 0.1.14 独立服务端
├─ ModSDK/tools/sh_patch.exe                 # 源码补丁工具
├─ ModSDK/gunner/bin/sh_gunner.dll           # 枪手示例 DLL
├─ verify-integration.ps1 / verify.cmd       # 资产与运行文件检查
└─ scripts/                                  # 构建、打包脚本
```

上图中 `assets/base` 的原版媒体、`mods/` 和根目录的运行文件属于本地整合或构建产物，不进入 Git；仓库只跟踪源码、项目自有词典词条和说明文档。

## 资源加载方式

本地已有完整媒体目录时使用 **本地媒体目录模式**，不需要 `asset_paths.json`，也不依赖 Steam 安装路径：

- 源码中的 `AssetPaths::resolve` 已改为：**命令行 `--game-assets` 显式覆盖优先；没有显式参数时，只要本目录存在 `assets/base/data/rigs`，就直接使用本目录媒体**，不再被 `STONEHEARTH_STEAM_DIR`、`asset_paths.json` 或 Steam 自动发现覆盖；
- `assets/base` 作为 `stonehearth` 命名空间的目录资源包；
- `assets/base/data/kingdoms/rayyas_children` 与 `northern_alliance` 作为两个王国的目录资源包；
- `assets/core/definitions/*.zip` 继续提供原版玩法 JSON，不覆盖媒体目录中的文件。

该优先规则已写入本分支源码：存在本地完整媒体目录时，即使设置了外部游戏目录或 `asset_paths.json`，也会优先使用本目录媒体；在全新克隆且没有本地媒体时，则按命令行参数、环境变量、`asset_paths.json` 和 Steam 自动发现查找原版安装。

`assets/base/locales/en.json` 与 `zh-CN.json` 在 Git 分支中只保存项目自有词条：上游 0.1.14 的 8,542 个键，加上本地改动的 2 条 Alt+滚轮提示。原版《石炉》的 9,371 条内容词条和中文译文不进入公开分支，须由玩家自备的合法原版安装提供。

本地完整整合副本（不入 Git）把原版 9,371 条内容合并进了这两份词典，因此本机词典各 17,913 个键；不要用原版文件直接覆盖。原版主包的 `locales/supported_languages.json` 是语言清单元数据，不是词典；项目目录词典加载器会把 `locales/*.json` 都当作词典，因此不放入 `assets/base/locales`。

## 构建

克隆仓库不包含编译产物；按下面流程构建后会生成运行文件。完整本地整合目录（已备齐原版媒体）在构建后可直接运行，不需要额外包装。

需要 Windows x64 和支持 Rust 2024 的稳定版 Rust。通常使用 MSVC 工具链（Visual Studio Build Tools 的“使用 C++ 的桌面开发”工作负载与 Windows SDK）；也可按项目的 GNU 工具链说明构建。

```powershell
pwsh -File .\scripts\build.ps1
```

构建脚本会生成：

- `StonehearthRustRe.exe`（客户端）
- `sh_server.exe`（独立服务端）
- `assets/core/bin/sh_core.dll`
- `ModSDK/gunner/bin/sh_gunner.dll`
- `ModSDK/tools/sh_patch.exe`

## 运行

直接运行构建后的 exe，不再需要额外包装：

```powershell
.\StonehearthRustRe.exe
.\sh_server.exe --port 27550 --max-players 8
```

当前 0.1.14 的存档格式是 **11**，联机协议 **30**，模组接口等级 **8**。0.1.6/0.1.7 的格式 10 存档不能直接载入，需要用对应旧版打开。首次运行会在本目录生成 `settings.json`、`mods_config.json`、`logs/`、`saves/` 等运行数据。

`verify.cmd` 用于核对完整整合目录的媒体与运行文件；未放置 `assets/base` 原版媒体的纯源码克隆会显示 `MISSING`，这不代表源码无法构建。

## 说明

- `assets/base` 来自本机原版游戏，体积大且属于原版权利人的资源，不应随源码仓库或公开分发包提交/分发。项目的 `.gitignore` 默认忽略 `assets/base/*`，只保留项目自有词典词条。
- `assets/core/definitions` 中的原版 JSON 也不在本项目 MIT 许可范围内。
- 本地构建的运行文件须与同版源码、核心 DLL 配套；不要混用旧版客户端、核心 DLL 或存档（存档格式 10 → 11）。

## 本地整理时的验证记录

- 资产加载：5/5 模组（`stonehearth`、`sh_core`、`rayyas_children`、`northern_alliance`、`gunner`）成功挂载，诊断问题 0 项。
- 玩法数据：成功加载 852 种物品、18 种作物、524 条配方和 15 个战役入口。
- 0.1.14 合并后两个工作区的 `cargo build --workspace --locked --release` 均通过；`cargo test --workspace --exclude sh_client --release` 通过，依赖本机媒体与 ACE 原生扩展的集成用例按设计忽略。
- 独立服务端 0.1.14 冒烟：加载 5/5 模组、诊断问题 0 项，世界初始化完成并成功监听端口 27550，在线人数上限为不限。
- 0.1.14 客户端启动至主菜单：窗口标题 `Stonehearth Rust Re · Vulkan`，5/5 模组、界面与资源就绪，无致命错误。
- `verify.cmd` 检查的定义包、媒体目录、词典和运行文件全部为 OK。
