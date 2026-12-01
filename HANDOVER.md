# FN Cloud Sync 交接文档 · 0.2.2-rust.2

日期：2026-12-01。读者：接手本 ZIP 的开发者或模型。业务基线：nijigenCG/fn-cloud-sync，提交 `96d529af900b3635c31fc247c800071205477a34`（0.2.1）。本版 Cargo 版本为 `0.2.2-rust.2`，fnOS manifest 版本为 `0.2.2`。

## 接手时必须理解的状态

用户已经否决上一轮 `0.3.0-dev.1` 独立同步引擎。那一版缩减了服务商、旧任务与加密兼容；用户确认旧版本的 OneDrive、Google Drive、百度可以正常使用。不要把被否决版本的四类 provider 设计或新任务数据库合入当前业务基线。

本包重新以原业务实现为基础，公开宿主 C++、生命周期业务、三个小型 C/C++ 入口及 Python 构建工具已移植到 Rust。原厂 Cloud Sync 的全部服务商、授权、同步、数据库、加密、WebAPI 和前端继续由原实现承担。完整原厂业务还没有一比一翻译成 Rust；Node、Redis、nginx、DSM 库和九个薄 Bash 平台入口仍存在。这个边界在 README、需求和验证记录中均明确标注。

当前应按“原功能全部保持的逐模块迁移分支”继续工作。源码包提供完整构建与复现步骤，官方 fnpack 本地打包和飞牛 ARM64 的隔离运行已通过；仍需隔离测试 NAS 的 App Center 和真实云账号验收；不能仅凭构建、静态闭包或文件哈希宣布生产升级与完整纯 Rust 验收通过。

## 从哪里开始

依次阅读 `REQUIREMENTS.md`、`docs/FEATURE_MATRIX.md`、`docs/VALIDATION.md`、`docs/TRANSLATION_MAP.md`。`BUILD.md` 提供固定工具链、官方输入、Rust SDK 调用、ARM64 构建、staging 与打包命令。`SOURCE_MANIFEST.json` 是源码 ZIP 打包时生成的文件清单；源码树本身没有预先维护一份会变旧的清单。

主要证据：

| 文件 | 用途与边界 |
| --- | --- |
| `docs/evidence/provider-preservation.json` | 固定原厂包、默认服务商、OAuth 分支、原 ELF 与可获得源码的边界 |
| `docs/evidence/vendor-preservation.json` | 实际 staging 的 Cloud Sync 包逐文件前后摘要；只有原 UI 补丁允许改变 |
| `docs/evidence/staging-preservation.json` | 构建输入、ARM 二进制、rootfs 与平台入口的实际生成结果 |
| `docs/evidence/dependency-report-rust.json` | Rust 审计器扫描当前完整 rootfs 的依赖闭包；不能证明业务等价或允许删除库 |
| `docs/evidence/HOST_PARITY.md` / `differential-report.json` | 固定 C++ 原代码与 Rust 的 249 个共享输入；保留未通过的输入 |
| `docs/evidence/PORT_REVIEW.md` | SIGPIPE、字节流、NSS、connect 超时与生命周期退出码等差分和修复 |
| `docs/evidence/DECOMPILATION_REVIEW.md` / `decompiled/` | 六个原库函数的真实局部反编译、地址、哈希、局限和下一步调用链 |
| `docs/evidence/compat-helper-abi.json` / `abi-unwind-*.json` | C++ 对象布局与异常边界，修复前后实际进程结果 |
| `docs/evidence/sdk-rust-extraction.json` | Rust 调用原 SDK 完成实际 SPK 验签/提取并核对三个成员 |
| `docs/evidence/cloudsync-api.json` | 原 61 个 Cloud Sync WebAPI 方法声明 |
| `docs/evidence/rust-translation-status.json` | 各层语言状态；61 个业务方法均明确标为原厂执行 |

`docs/history/0.2.1/` 保存历史说明。原始 `elf-dependency-report.json`、`pruning-dry-run.json`、`sdk-build-check.json`、`cloudsync-imports.json` 是固定原版的资料，新版本验证以新报告为准。不要把历史数字和本轮结果混用。

## 必须保持的产品与数据合同

应用 ID 为 `cloudsync-native`，共享目录名为 `CloudSyncNative`，服务为 `cloudsync-native-runtime.service`，状态为 `/var/lib/cloudsync-native`，管理端口为 `15132`，SSO socket 为 `fnos-sso.sock`。保留原 `fnos-storage.json`、`volume/@cloudsync`、原 rootfs 持久目录与旧账户初始化。

保持原 30 秒单次票据、64 票据上限、4 个 worker、16 个连接、Origin/IP 绑定、管理员撤权与 Cookie 流程。应用进入 `/?launchApp=SYNO.SDS.DSCloudSync.Instance`。不要建立新的授权入口、要求用户重新创建全部任务或换一种加密格式来绕开迁移问题。

24 项默认服务商数组只是前端 fallback；非空 `get_available_clouds` 响应优先。32 个 OAuth case、38 个 UI ID、26 组后端配置分别代表不同清单，不能相加为当前在线支持数量。OneDrive 个人/商业、SharePoint，Google Drive/Shared Drive，以及百度对应的历史 ID 和旧任务都要保留。

## Rust 代码结构与容易重新引入的差异

`src/common.rs` 提供文本和字节两类接口。原 C++ 字符串允许任意字节，命令输出、HTTP Cookie 和 User-Agent 应按字节处理；只有确实为文本的调用方才解码。Rust Command 默认改变 SIGPIPE 处置，当前进程启动路径显式恢复原继承行为。

`src/configure.rs` 移植卷发现、嵌套挂载、旧映射核验、只读继承、DSM 账户/共享初始化和 API 请求顺序。原 json11 的键排序、空格、数值和转义兼容位于 `json_dump`。目前两个孤立 surrogate 输入仍与原解析器不同；差分报告保留失败，不得删样本或改变比较口径获得全通过。

`src/gateway.rs` 保留原协议和 worker 队列；测试使用真实 socketpair 和 loopback HTTP。隔离运行已验证真实 AF_UNIX 监听、指定管理员票据、实际原会话 Cookie 和重放拒绝。App Center 网关注入和浏览器仍须在隔离测试 NAS 实测。测试 feature `gateway-test-sandbox` 不得进入生产包；staging 会拒绝该构建标记。

`src/runtime.rs` 保留原 rootfs 升级、旧数据冲突保护、原厂进程顺序和 ready/notify 逻辑。已经回收的子进程移出清理集合，避免 PID 重用时误发信号。rootfs 校验失败不得破坏旧库、旧任务或原 runtime。

`src/lifecycle.rs` 保留原 systemd 属性、退出码、stdio、状态检查和路径。平台入口由 Rust 打包器生成两行 Bash，仅通过固定 argv[0] 执行 `cmd/cloudsync-hook`；hook ELF 与 app 内宿主相同。安装前无需依赖 TRIM_APPDEST 下尚未安装的程序；旧版本升级初始化保持原入口。0.2.2-rust.2 从受 root 保护的同包命令 ELF 启动 supervisor，网关重执行同一 inode。实际调用目录仍需通过独立 App Center 确认。

`src/bin/compat-helper.rs` 移植三个入口。WebMan=672/align8，HtmlHandlerV2=24/align8 已分别用 x86_64 与官方 ARM SDK 编译常量核对；这不代表已完成原页面渲染验收。五个 C++ 方法使用 `C-unwind`；VendorLibrary 的映射保留到进程退出，不能重新在 Drop 中 dlclose，外部异常的 typeinfo 和析构函数可能仍在该 DSO 中。库体仍为原库，禁止把 FFI 边界计为 Rust 重写。

GNU/glibc 是当前明确目标。更换 musl 会改变 NSS 和原 DSM 动态加载边界。固定 SDK 与原库哈希不能只通过改字符串更新；升级输入必须重新核对 ABI、行为与数据兼容。

## 构建器与原厂输入

`xtask/src/stage.rs` 保留原 DSM 93 项明确成员、16 个前缀、顶层共享库选择和整个 Cloud Sync 包；不自动裁库。`ui.rs` 只应用基线已有的 standalone 与 FileChooser 补丁。新 rootfs 依赖审计失败时不能生成归档。

归档保留原 UID/GID/权限。构建用户新建的 mode 0000 文件在审计/读取期间临时加 owner-read，随后恢复；不得放宽输入目录或最终 shadow 权限。源码 ZIP 不含原厂包、SDK、rootfs、账号令牌或用户数据库，依 BUILD 从固定官方输入重建。

`xtask/src/sdk.rs` 是原 SDK 验签调用的 Rust 适配。实际签名算法仍由 SDK 库执行。不要把调用器移植写成“已经纯 Rust 实现 Synology 归档签名验证”。

## 下一轮必须先完成的工作

1. 在隔离测试 NAS 上安装本次 ARM64 构建，使用 App Center 实际图标和启停界面验证：预安装、首次启动、已有 0.2.1 升级、重复启动、失败恢复、保留数据卸载。确认同包 hook 被保留且可执行，核对安装后的 target/cmd 归属；本地 fnpack 归档保留构建 UID/GID1000，安装器对 run-as root 的归属处理待实测。保留可回滚的原安装包和数据快照。
2. 使用用户已确认可用的原版本与相同的授权测试账号，先记录 OneDrive、Google Drive、百度的登录/续期、目录列举、上传/下载、暂停恢复、断点、删除/重命名、冲突、限速和错误处理。记录协议、副作用和本地数据库变化，排除凭据和用户文件内容。
3. 对全部 61 个 API 建立请求、响应、权限、事件和副作用 fixture。覆盖原数据库与加密样本、计划、通知、选择性同步和界面。纯文件保留已经有证据；下一阶段需要真实行为样本。
4. 沿反编译报告的真实调用链迁移原厂模块。先恢复完整类型、参数、错误映射、状态机与其调用方，再替换一个边界清楚的模块。GetAvailableClouds 已有七个原厂 HTTP 输入输出对照，见 `docs/evidence/available-clouds-arm64.json`。它还涉及前端 fallback，Baidu SliceUpload 涉及外部回调和分片状态，GD/OneDrive 下载涉及身份刷新和 HTTP 错误分流，不能只根据函数名补一个通用请求。
5. 原模块与 Rust 模块在同输入、同服务端状态及同持久化样本下通过差分后，才切换该模块。未迁移的原模块继续执行。完成所有调用链后再删其旧库、服务或 Node 逻辑；最终对运行包和所有 dlopen 路径做语言与依赖审计。
6. 在同一 NAS、同一文件集上测量安装体积、进程/PSS、空闲 CPU、首启、扫描、传输与中断恢复。当前没有低占用或吞吐提升的实测结论。

## 给下一模型的直接提示词

继续本 ZIP 的 0.2.2-rust.2 原业务保持分支。先读 REQUIREMENTS、VALIDATION、TRANSLATION_MAP 和反编译证据。用户要求必要前端之外最终全部用 Rust，一比一保持原版完整功能；OneDrive、Google Drive、百度及其余原服务商绝不能变成“计划支持”。保留现有任务、数据库、加密格式、API、界面与应用标识。公开宿主的 Rust 移植已经存在，原厂同步、服务商与 DSM 必要库仍未翻译完成。请在实际原实现和样本基础上逐函数/逐模块翻译，运行原版对照和目标机回归后再替换。禁止另起缩减引擎，禁止根据导出符号臆造协议，禁止通过改需求、隐藏功能、删失败测试或把 FFI 调用原库称为纯 Rust 完成。工作成果须包含源码、原/新行为证据、剩余模块、真实测试状态及新的可校验交付包。
