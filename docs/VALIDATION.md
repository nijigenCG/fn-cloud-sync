# 验证记录 · 0.2.2-rust.2

本次在 fnOS ARM64 实机内使用独立挂载、PID 和网络命名空间，只打开回环网络。原 `/vol2`、`/vol3` 在隔离环境内由 Btrfs 测试目录覆盖。测试数据库、账户和配置由隔离的 0.2.1 初始化，生产应用和任务不参与测试。

## ARM64 实测

| 验收 | 本次结果 |
| --- | --- |
| GNU 原生编译 | Rust 1.100.1、宿主 glibc 2.36。ARM64 release、锁定依赖、fmt、严格 Clippy 通过，70 项 Rust 测试全部通过。 |
| 本地 FPK | fnpack 1.2.4 生成 163,683,675 字节的 FPK。解包实际校验 cmd 主程序、应用 ELF、0755 入口和预安装回调。 |
| 启动保护 | 实机已安装旧应用的 target ELF 模式为 0775，应用账号 ACL 具有写权限。新实现从受 root 保护的 cmd hook 启动 supervisor。测试执行薄壳、检查 systemd 参数，0775 hook 被拒绝。systemd 命令用隔离夹具模拟。随后直接从该 hook 启动真实服务。 |
| 升级和回退 | 依次走 0.2.1、错误 checksum 拒绝、Rust 升级、Rust 复启、0.2.1 回退。测试库 inode、SQLite quick_check、配置标记和 Btrfs 路径均通过检查。 |
| SSO 和原界面入口 | 真实 Unix socket 拒绝非管理员和错误 UID。票据兑换 204、重放 403，原单应用 CGI 返回 200。App Center 网关注入和浏览器 UI 待实测。 |
| 原厂 API | 隔离的原厂账户通过原登录 API 取得测试会话。两版 `list_conn` 响应匹配，匿名批量请求返回 119。七个配置输入的 `get_available_clouds` 响应一致。 |

从进程启动到隔离 `READY=1` 的单次观测为 0.2.1 启动 4.525 秒，升级 3.628 秒，复启 1.510 秒，回退 3.920 秒。每个阶段只有一个样本，尚无同任务集性能结论。

固定输入重建保留 790 个原厂业务文件、24 项默认服务商数组和 61 项 WebAPI 声明。静态扫描 578 个 ELF，闭包 274 个，缺失或未解析均为零。FPK SHA-256 为 `04090f62ad2b37d85fa9b3387eceeb86a70ef72c05f7cd951b6656399150ee37`。[机器可读记录](evidence/fnos-arm64-rust2.json)

服务商配置原件通过 `clouds` 字段选择服务商。实测覆盖缺失文件、空数组、六个已知名称、未知值、大小写、重复项、错误字段及畸形 JSON。其中畸形 JSON 在 HTTP 200 的 WebAPI 响应里返回错误码 401。[原版行为样本](evidence/available-clouds-arm64.json)

## 待验收

- 隔离测试 NAS 的 App Center 安装、升级、卸载保留和飞牛桌面点击直达。
- OneDrive、Google Drive、百度的真实账号、续期与传输。生产任务和令牌没有导入隔离环境。
- 原厂加密、旧真实任务、剩余 API 与事件的行为差分。原厂业务模块继续执行其原实现。

---

# 交接版 0.2.2-rust.1 的历史验证

日期：2026-12-01（UTC+8）。基线提交：`96d529af900b3635c31fc247c800071205477a34`。执行环境为 x86_64 Linux；通过官方 GNU SDK 交叉编译 ARM64。原厂输入固定为 Cloud Sync ARMv8 2.7.3-2721、DSM DS223 7.3.2-86009。

## 本轮结论与适用范围

Rust 宿主、兼容入口与构建器已经实际编译；70 项 Rust 测试通过；完整原厂业务包完成保留检查和官方 fnpack 本地打包。249 项原 C++ / Rust 共享输入差分中，247 项匹配，2 项非法 Unicode 输入仍有差异。该结果不等于原厂全业务已完成 Rust 翻译或已在 NAS 验收。

完整运行时仍包括原 Cloud Sync 引擎/服务商、DSM 库、synonode、Redis、nginx、必要系统工具及九个薄 Bash 平台入口。完整纯 Rust 的最终要求尚未通过。真实 fnOS 安装与升级、全部云账号、旧任务与加密往返、浏览器单应用入口和性能测量均未在本环境执行。

## 实际执行的代码检查

| 检查 | 结果 | 原始证据 |
| --- | --- | --- |
| `cargo test --locked --offline --workspace` | 70 passed，0 failed，0 ignored | `evidence/verification.json`、`validation-output/rust-tests.txt` |
| Rust 宿主 lib | 49 项通过 | configure、gateway、common、runtime、lifecycle |
| 兼容入口单元测试 | 2 项通过 | SDK 对象布局常量、状态参数/退出码 |
| 程序入口进程测试 | 2 项通过 | 两种继承 SIGPIPE × 两种生命周期入口；helper 关闭 pipe 行为 |
| Rust xtask | 17 项通过 | 归档/权限、UI精确补丁、生产标记、SDK成员/摘要、虚拟rootfs依赖搜索 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过 | `validation-output/clippy.txt` |
| `cargo fmt --all -- --check` | 通过 | `verification.json` |
| x86_64 release 全 workspace | 通过；版本、production标记、helper ABI诊断已运行 | `verification.json` |
| AArch64 GNU release host/helper | 真实交叉编译通过；没有执行 ARM64 二进制 | `verification.json`、`elf-arm-*.json` |
| Cargo 活动依赖图 | 54 个实际活动包；显式原生代码依赖禁用表无命中 | `cargo-dependencies.json` |
| 当前源码树 | Rust 业务/构建文件检查通过；必要前端与非执行参考文本分别列出 | `source-tree-audit.json` |

54 个活动包包含开发/测试与 workspace 工具。依赖图的禁用表检查不能证明所有第三方源码的每个字节都为 Rust；源码树检查也不覆盖从固定原厂输入生成的完整运行时。`.cpp.txt`、`.rs.txt`、Shell 夹具和反编译 `.c.txt` 为参考资料，不参与正常 Cargo 产品构建。

## 原实现与 Rust 的实际对照

| 对照 | 结果 | 比较范围 |
| --- | --- | --- |
| 原 common/configure 共享输入 | 247/249 匹配；比较器正确返回 exit 1 | 231 项完整 JSON 值比较全部匹配；18 项结果状态比较中16项匹配 |
| configure 原厂命令输出 | 4/4 一致 | 正常/失败 × required=true/false；stdout 含非 UTF-8 字节 |
| 原 Bash 生命周期 | 24/24 一致 | 4种输入 × 父SIGPIPE DFL/IGN × Rust直接/实际生成薄壳直接/薄壳经Bash |
| 原 C 包状态 helper | 2/2 一致 | 关闭 pipe 读取端；DFL时signal13，IGN时exit0，stderr均空 |
| 原 C++ / Rust common signal mask | 该项一致 | 父thread阻塞SIGUSR1，两个子进程SigBlk均为0000000000000200 |
| 外部 C++ 异常边界 | 6/6符合所设终止预期 | 原C++、Rust panic=abort/unwind × 正常/抛出；此为合成fixture |

共享输入涵盖卷与账户别名、UUID/FSROOT、旧映射、嵌套挂载、只读选项、目录边界、URL/表单、JSON保存与解析。原 json11 接受孤立 `\uD800` / `\uDC00` 并输出非法 UTF-8，Rust serde_json 拒绝；两例保留为失败。另有两种底层目录错误均拒绝操作，按事先确定的 outcome 规则比较；不同异常文本仍写入报告。没有删除失败输入或改成全通过。

生命周期薄壳来自本轮实际 ARM64 staging；本机对照时复制其脚本，并用同源码 x86_64 release hook 执行。未修改最终 ARM64 包，未操作真实 systemd unit 或生产状态。

原 C++ configure 的30项检查和 gateway 的113项unit checks曾在本轮作为参考执行通过，单独记录，不加进70项Rust计数。原 Python GatewayIntegration 的10项因当前环境不允许AF_UNIX listener而全部跳过；跳过不计通过。Rust gateway 11项测试使用实际socketpair/loopback HTTP，其中完整AF_UNIX监听链仍待目标设备。

异常探针只比较正常返回和异常终止信号。原C++与Rust的stderr和展开清理轨迹存在差异；6/6不能解释为真实DSM方法或完整异常语义逐字节相同。原始fixture快照hash与后续SIGPIPE代码审查hash已分开。

## 原业务保留与完整构建

最终使用 `cargo xtask package-stage` 对固定原厂输入执行完整构建。证据见 `staging-preservation.json`、`vendor-preservation.json`、`dependency-report-rust.json`。

- 保留原 DSM 93 项明确成员、16 个前缀与原共享库选择，共选中 6,089 条原 DSM 成员。
- 原 Cloud Sync 的790条文件记录全部保留。实际变化只有 `app/config`、`app/dscs_package.js`、`app/dscs_package.js.gz`，均为基线已有的单应用/目录选择补丁；没有删除服务商业务文件。
- 原24项默认服务商数组完全相同，61项WebAPI声明保留；OneDrive、Google Drive、百度及原变体继续通过原厂实现执行。默认数组不代表在线可用性，动态发现逻辑继续保留。
- 静态扫描578个ELF，按原入口及显式动态根得到274个ELF的依赖闭包；missing、unresolved、parse errors、search warnings均为0。没有执行静态自动裁库，报告明确 `safe_to_prune=false`。
- 生成rootfs.tar.gz，共7,048条归档成员。归档内重新计算全部790个业务文件摘要，与保留清单一致。
- 三个Rust兼容入口保持有效归档硬链接；原 `etc.defaults/shadow` 保持mode0000、uid0、gid0。临时读权限已恢复。

### 实际构建产物摘要

| 产物 | 字节数 | SHA-256 |
| --- | ---: | --- |
| ARM64 host | 754,480 | `1ebdb7c12210a8d0808b4102fed817f3e1daed91c23c416db58bc39d2187fc47` |
| ARM64 helper | 394,016 | `50e32dae91f89f1c4acef88982903a3586797b8b2d70b0a1e755e57757529ec5` |
| rootfs.tar.gz | 163,929,594 | `5b12c84182e806ac7a18d37f8dfb1ed88d0935cb571fe549ecd049e301068591` |
| 本地未签名 FPK | 163,687,540 | `38dd549a80f913eaf755646078d053b8c17090a0cca01b234d073f75efa4a1c4` |

这些文件由本轮实际构建生成；源码交付ZIP没有捆绑原厂运行包。重新构建的归档时间戳等元数据可能变化，不承诺不同环境FPK字节完全相同；固定输入和关键文件摘要用于核对。

## 官方 fnpack 与平台入口

实际使用官方 fnpack **1.3.3** 执行 `build --nosign --directory ...`，退出0。证据为 `fnpack-validation.json`，包含官方URL、观察到的工具摘要、完整入口和归档核对结果。

外层FPK有20条目，内层app.tgz有14条目。外层 `cmd/cloudsync-hook` 为独立AArch64普通ELF，摘要与内层host相同；没有跨内外归档的悬空硬链接。九个两行Bash入口保留正确字节和0755执行位，生命周期逻辑在Rust中。这个设计兼顾安装前回调与从旧C++版本升级时的新逻辑入口。

`--nosign` 产物只用于本地验证，没有作为生产安装包放入交付ZIP。官方打包器保留构建用户UID/GID1000，fnOS安装器对run-as root的归属处理尚未观察；实机必须核对安装后target/cmd所有者，与原生命周期的root-owned要求一致。fnpack成功不能代替App Center安装和启动验收。

`staging-preservation.json` 的 `fpk_built=false` 记录的是staging命令结束当时的范围；后续实际fnpack成功由独立 `fnpack-validation.json` 记录，没有回写旧报告冒充同一命令已执行全部步骤。

## 原库反编译与 SDK 验证

Ghidra12.2 + JDK25已实际对固定 `SYNO.CloudSync.so` 导出6个函数的局部伪代码：GetAvailableClouds、百度SliceUpload、Google上传与下载、OneDrive默认盘与下载。每个函数的ELF地址、大小、Ghidra image base与原始输出均已核对。全局分析预算180秒后超时，622个外部符号未解析；本轮没有完成全库反编译或六函数的生产Rust替换。

61项API各自的原声明和候选handler地址已写入 `api-port-status.json`。名称对应与真实dispatcher验证分开；当前原厂业务Rust方法完成数为0。后续应按真实调用图和行为样本继续迁移。

Rust SDK调用器实际验证并提取固定SPK的INFO、package.tgz、scripts/start-stop-status，三个成员摘要与原SDK提取结果一致。原SDK仍执行签名算法，库体未Rust化。

## 尚未通过的最终验收

真实fnOS ARM64安装、0.2.1存量升级、实际图标进入、AF_UNIX/SO_PEERCRED、NSS目录账户、rootfs挂载、原DSM CGI与库调用、原任务恢复、服务商真实授权和续期、传输/冲突/加密回归、全部API与事件、性能对比均尚待执行。不存在完整纯Rust、全功能等价、已实机验证或更低占用的结论。

## 源码交付校验

`source-zip` 逐文件写入 `SOURCE_MANIFEST.json`，记录固定基线、文件大小和SHA256。`delivery-zip` 会重新读取源码ZIP并核对全部清单，再加入需求、交接、验证文档、外层清单与SHA256SUMS。打包器拒绝已有输出，排除SDK/原厂运行包、构建产物、用户数据库和凭据。交付包内的文档与源码使用同一版本；最终ZIP摘要另在交付说明中提供，避免文档自包含摘要形成循环。
