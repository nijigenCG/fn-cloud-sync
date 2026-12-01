# 原厂 ELF、ABI 与依赖分析

0.2.1 在 ARM64 飞牛构建时，原清单遗漏了 `libldb.so.2.4.4` 和 `libtevent.so.0.11.0` 按自身 RPATH 解析的 `/usr/lib/samba/libreplace-samba4.so`。补回同版 PAT 的这个原厂成员，并将原厂 PersonalUpdater 纳入审计后，兼容版实际 rootfs 的 41 个入口、17 个动态根和 274 个 ELF 闭包成员均可完成静态解析。未解析依赖为 0。渲染 CGI 去掉了对 `WebMan::In()` 请求参数对象的直接修改，对应去除直接链接项 `-ljson`。原版渲染库的传递依赖继续由构建器核对。

分析日期：2026-11-30。适配源码基准：`b672493563c871761dffe23b3e2842bada78dd25`。

## 已取得并检查的真实输入

本次已下载官方 Cloud Sync ARMv8 2.7.3-2721，并逐字节核对仓库原有
`sources/SHA256SUMS`。使用官方 DSM 7.3 x86_64 SDK 的
`libsynocodesign.so.7` 执行仓库现有 `lab/synoarchive.py`，输出
`signature_open=ok members=42`，再提取 `INFO`、`package.tgz` 和启动脚本。
`package.tgz` 实际使用 XZ 压缩，应让 `tar -xf` 或 Python `tarfile` 自动识别。

| 输入 | SHA-256 | 核实方式 |
| --- | --- | --- |
| CloudSync-armv8-2.7.3-2721.spk | `97da239d3ed6c2439bf49815668a4df2e5a9a0e45702bd175fbb6b1bf9182f59` | 与仓库预先记录的摘要一致，且官方 SDK 验签成功 |
| 其中的 package.tgz | `6a992b2c2b0e36256841dbcf8e4152d291b566cbbec3e02151f83cd8c47565b4` | 来自上述已验签 SPK |
| ds.broadwellnk-7.3.dev.txz | `358db0a91c7e057d313d2928bd4c606fde93f84458c968ec647c83012b37e39d` | 从官方 HTTPS 下载后计算的观察值；不是仓库原有预置摘要 |
| SDK x86_64 libsynohtmlhandler.so.7 | `e206fd8f89a5e04e5bfdf3a04a4232fdd7f1da6092bce5c962adda3c162d0837` | 从上述 SDK 提取，用于头文件及辅助反汇编分析 |
| DSM_DS223_86009.pat | `7f8bd35b2b37873c17fa0f7294b295599d6c368a4847b47652a2ee556cac7a3f` | 与仓库原有摘要一致，官方 SDK 验签成功，50 个成员 |
| PAT 内 QuickConnect-armv8-1.0.9-0171.spk | `c1a5055bbef210662a1488b7a72842149f6782915a7cca1ea362c9d8356ebce1` | 与现有构建文档摘要一致，官方 SDK 验签成功，22 个成员 |
| DSM ARM64 libsynohtmlhandler.so.7 | `bc108014c258a37102e3e8ec4a4bcb74968ed2dc6309b1ec6781b45b9d579e8a` | 来自已验签 DS223 PAT；实际 ARM64 应用入口分析对象 |

来源：[Cloud Sync SPK](https://global.synologydownload.com/download/Package/spk/CloudSync/2.7.3-2721/CloudSync-armv8-2.7.3-2721.spk)、
[DSM 7.3 broadwellnk SDK](https://global.synologydownload.com/download/ToolChain/toolkit/7.3/broadwellnk/ds.broadwellnk-7.3.dev.txz)。
DSM 系统库来自 [DS223 7.3.2-86009 PAT](https://global.synologydownload.com/download/DSM/release/7.3.2/86009/DSM_DS223_86009.pat)。

SDK 的 x86_64 库仅供分析机解包使用。应用目标仍为 ARM64。官方下载、解包文件、
SDK、原厂 JavaScript、动态库、分析环境均放在忽略的 `.tmp/` 中，不进入源码 ZIP。

## Cloud Sync 包内的实际结果

扫描获得 **13 个 ARM64 ELF 文件、51 种不同的直接 DT_NEEDED 名称**。
其中 `libsynohbkp-app.so` 和 `libsynohbkp-app.so.1` 是两个内容摘要相同的普通文件；
此处按包内路径计数。下表的导入/导出数来自 ELF 动态符号表，包含 C++、运行库、
弱符号等，不代表同样数量的独立业务功能。

| 包内文件 | 字节数 | 直接依赖数 | 动态导入 | 动态导出 | SHA-256 |
| --- | ---: | ---: | ---: | ---: | --- |
| bin/cloud-sync-starter | 1,093,816 | 48 | 410 | 24 | `807e0406587a41cbe2fe2e73f851dd25e66765ddd2ba29894dccae53bcb74c3c` |
| sbin/syno-cloud-syncd | 6,640,491 | 48 | 659 | 464 | `a111306af68d14960f3a77a3c178c93d7cfa615f1962a647e2bb60680441e12e` |
| lib/SYNO.CloudSync.so | 5,176,208 | 23 | 664 | 5,265 | `db40f9c1e6f1270b2cfffc3c55e3331501541a96b367780edd926357713f9aa1` |
| app/cloudsync.cgi | 284,576 | 5 | 57 | 3 | `9ede58ba06fe148ad8a1278173451744995d7bc2cf2388e17316ab728653fc31` |

前三个文件没有 section header，普通依赖扫描仍然可用；仅扫描 `.dynsym` section
会错误地产生“没有导入”的结果。本次工具通过 `PT_DYNAMIC` 的 `DT_SYMTAB`、
`DT_STRTAB`、`DT_HASH` 恢复动态符号，并支持仅有 GNU hash 的无节头 ELF。

`SYNO.CloudSync.lib` 声明了 **61 个 v1 WebAPI 方法**。其真实路径为
`/var/packages/CloudSync/target/lib/SYNO.CloudSync.so`，`authLevel=1`，
应用权限名为 `SYNO.SDS.DSCloudSync.Instance`。方法包括连接/任务创建、暂停/恢复、
计划、选择性同步、加密密钥导出、各服务商测试/枚举及重新授权。
新界面或新后端若只实现任务列表、暂停、恢复，无法覆盖这套接口范围。

## DSM 系统库的实际闭包

对 DSM PAT、Cloud Sync SPK 和原构建使用的 QuickConnect relay 库组成的分析树执行
了完整 ELF 扫描。入口清单见 [dependency-profile.json](evidence/dependency-profile.json)，
包含原启动流程的实际原厂可执行文件及显式指定的 WebAPI、PAM、NSS、Cloud Sync 插件根。
原厂 `cgi-keygen` 是 Shell 脚本，已单独检查，其解释器和调用的本机程序均列入入口。

| 项目 | 观察结果 |
| --- | ---: |
| 完整 DSM + Cloud Sync 的 ELF 文件路径数 | 2,430 |
| 当前入口清单的静态依赖闭包 | 270 |
| 无法解析的 DT_NEEDED / PT_INTERP | 0 |
| 缺失的显式根 / ELF 解析错误 | 0 / 0 |
| `/usr/lib` 顶层 ELF 文件 | 495 |
| 其中在当前闭包内 | 192 |
| 其中未被当前清单引用的候选 | 303 |
| 这 303 个候选的未压缩字节总量 | 114,506,828 |

**303 个是待验证候选数，不能解释成已经安全删去的库数。** 现阶段未删除这些库。
完整 DSM 里未引用的程序、插件很多，不能把整棵 DSM 树的候选字节当成本项目安装包
能够节省的空间。这里专门列出原构建曾整体复制的 `/usr/lib` 顶层，以限定比较范围。

分析机不具备读取原厂四个特殊权限文本文件的权限。已直接从验签归档检查它们的文件头，
确认均非 ELF，然后将所有已识别 ELF 及装载所需软链接复制到独立的分析镜像再次扫描。
该操作没有修改原始展开树，也没有跳过任何已识别 ELF。最终 JSON 的 rootfs 标识已改为
输入版本说明，可以在其他机器按相同输入与清单复现。

源码包附带以下纯数据证据，没有原厂机器码：

- [cloudsync-api.json](evidence/cloudsync-api.json)：61 个 WebAPI 方法及声明中的权限属性。
- [cloudsync-imports.json](evidence/cloudsync-imports.json)：Cloud Sync 全部 13 个 ELF 的动态导入、
  各自已解析的依赖边和闭包中同名导出符号的候选定义库。
- [elf-dependency-report.json](evidence/elf-dependency-report.json)：ELF 摘要、依赖图、明确根、
  原因和候选清单；未包含无关 DSM 库的全部导入/导出列表。

“候选定义库”表示在闭包里找到了同名导出，实际符号版本、优先级与运行时绑定仍需验证。

## 有依据的替换边界

| 子系统 | 真实导入或声明样本 | 替换所需行为 |
| --- | --- | --- |
| 进程管理 | `SLIBCProcAlive`、`SLIBCReadPidFile`、`SLIBCExec`、`SLIBCBackgroundExec` | PID 所属验证、退出码、信号、启动错误及进程生命周期 |
| 配置 | `SLIBCFileGetKeyValue`、`SLIBCFileSetKeyValue`、`SLIBCFileCheckKeyValue` | 文件格式、锁、原子写入及错误码 |
| 存储与挂载 | `SYNOMountVolAllEnum`、`SYNOMountVolInfoGet/Free`、`SYNOFSHasMountPoint`、`SYNOSpaceIsVolumeLockedByPath` | 卷身份、挂载状态、卸载/重挂载、离线检测 |
| 本地目录与共享 | `SYNOPathResolve`、`SYNOShareGet/Free`、`SYNOShareNamePathGet`、`SYNOShareDBEnumTypeMatched` | 共享映射、路径边界、目录枚举、重命名及共享属性 |
| 账号与权限 | `SYNOUserGet/Free`、`SYNOUserGetByUID`、`SYNOGroupListMember`、`SYNOACLGet/Set/PermGet` | 飞牛身份映射、ACL 与权限失败语义 |
| 配额和文件属性 | `SYNOQuotaGetByUID`、`SYNOQuotaSubvolumeQuotaGet`、`SYNOFSSetNodatacow` | 文件系统能力探测、配额、可选特性的降级语义 |
| 通知 | `SYNOLogSet1`、`SYNOSysNotifySendNotifiction` | 日志字段、错误通知和节流 |
| WebAPI | `libwebapi.so`、`libwebapi-DSM5.so`、上述 61 个方法 | 登录、权限、批量请求、错误码、任务及服务商数据模型 |

这些是可验证的 ABI 名称。它们不包含函数完整实现，也不证明替换实现已与 DSM 等价。
进程管理、配置、宿主身份等可逐项转为本项目源码；云端同步协议、旧数据库、加密兼容
需要独立的行为测试和迁移方案。不可用统一成功返回值代替错误、锁和权限语义。

## 已完成的局部 ARM64 反汇编

`app/cloudsync.cgi` 保留静态符号和 DWARF 信息。使用 Capstone 对真实 ARM64
指令进行离线反汇编，识别到：

| 方法 | 虚拟地址 | 字节数 | 确认的行为 |
| --- | --- | ---: | --- |
| `DSCS::Authenticate()` | `0x2160` | 20 | 设置参数后尾调用 `WebMan::IsAuthorized`，存在实际认证逻辑 |
| `DSCS::Process()` | `0x2fb0` | 380 | 读取请求参数，检查 `action=oauth` 后调用 OAuth 处理方法 |
| `DSCS::DoOAuth()` | `0x2634` | 2,420 | OAuth 回调页面处理；字符串包含 `cloudsync_oauth` 的 BroadcastChannel、sessionStorage、回调通知 |

`Authenticate()` 的参数传递可恢复为下面的行为表达；最后一个值对应 SDK 枚举，
应对照目标 SDK 的真实定义后使用：

```cpp
return webman.IsAuthorized(nullptr, 15, static_cast<CGI_CLIENT>(1));
```

本报告没有把反汇编指令直接拼成可替代原厂模块的源码。OAuth 回调的请求校验、
HTML/JavaScript 转义和页面间通信需要一起保留。单独生成一个回调成功页面会遗漏行为。

辅助检查 x86_64 SDK 的 `HtmlHandlerV2::PrintHtml()`，观察到它经私有实现对象的虚表
分派；SDK 头并未公开一个简单的 `SetApplication()` 方法。进一步检查
`HtmlHandlerV2Private::CollectTplValues`，在 `0x3be6f` 至 `0x3be9e` 的真实调用链
确认它读取 `getenv("REWRITE_APP")` 作为 `WebMan::In("launchApp", ...)` 的默认值，
再把结果传给 `JSConfigParser::ParsePathFromSynoman`。这提供了设置默认启动应用的
原厂依据；其余桌面框架与 ARM 目标的最终显示行为仍需要界面验证。

随后在 **实际 DS223 ARM64 库**上复核相同逻辑：
`HtmlHandlerV2Private::CollectTplValues` 位于 `0x353b0`，长度 3,832 字节。
通过 `DT_JMPREL` 和动态符号表核对 PLT 槽，获得下面的真实调用关系：

| ARM64 调用地址 | 已解析目标 | 证据 |
| --- | --- | --- |
| `0x357a8` | `getenv` | 参数指向 `REWRITE_APP`（`0x53438`）；PLT `0x1ce30`、GOT `0x73e58` |
| `0x357c0` | `WebMan::In(const char*, const char*)` | 参数指向 `launchApp`（`0x53448`），默认值为前次返回值；PLT `0x1c8d0`、GOT `0x73ba8` |
| `0x357cc` | `JSConfigParser::ParsePathFromSynoman(const char*)` | 接收 `WebMan::In` 返回值；PLT `0x1b6b0`、GOT `0x73298` |

可恢复的局部行为为：

```cpp
parser.ParsePathFromSynoman(cgi.In("launchApp", getenv("REWRITE_APP")));
```

这为本项目 C++ 入口选择 Cloud Sync 提供目标架构上的依据。没有据此声称已重建
`HtmlHandler` 的全部行为或整个同步引擎。

复现 ARM64 局部反汇编：

```bash
# Capstone 只安装到分析环境；应用运行和普通依赖扫描不需要它。
python3 -m pip install capstone
python3 tools/disassemble_elf.py \
  --elf .tmp/spk-2721/package/app/cloudsync.cgi \
  --symbol _ZN4DSCS12AuthenticateEv \
  --symbol _ZN4DSCS7ProcessEv \
  --output .tmp/cloudsync-cgi.asm

python3 tools/disassemble_elf.py \
  --elf .tmp/dsm73/rootfs/usr/lib/libsynohtmlhandler.so.7 \
  --symbol _ZN4SYNO3SDS20HtmlHandlerV2Private16CollectTplValuesERN4Json5ValueE \
  --output .tmp/htmlhandler-arm64.asm
```

该工具读取 ELF 的可装载段，校验函数范围，输出输入摘要、地址、大小和指令。
它支持 ARM64 与 x86；GNU `readelf` 存在时可识别未动态导出的静态函数符号。
输出文件只用于本地复核。源码 ZIP 不打包原厂完整反汇编或原厂二进制。

## 离线审计工具

`tools/elf_audit.py` 使用 Python 标准库，属于构建/分析工具，不是常驻应用依赖。
它读取文件，不执行目标 ELF，不调用 `ldd`，没有删除或自动裁剪操作。

```bash
python3 tools/elf_audit.py \
  --rootfs /path/to/extracted/rootfs \
  --entry /var/packages/CloudSync/target/bin/cloud-sync-starter \
  --entry /var/packages/CloudSync/target/sbin/syno-cloud-syncd \
  --entry /var/packages/CloudSync/target/app/cloudsync.cgi \
  --dynamic-root '/var/packages/CloudSync/target/lib/*.so*' \
  --dynamic-root '/usr/syno/synoman/webapi/lib/*.so*' \
  --dynamic-root '/usr/lib/security/*.so*' \
  --dynamic-root '/usr/lib/nss_syno/*.so*' \
  --symbols --strict --output dependency-report.json
```

生产依赖配置还需显式加入原厂 hooks、启动脚本调用的每个可执行文件、后台服务和
运行时确认的插件根。上面的命令用于说明参数，不是一份已经验收的完整最小清单。

报告包含 `inventory`、SHA-256、导入/导出、`PT_INTERP`、`DT_NEEDED`、
RPATH/RUNPATH、依赖边、明确根、保留理由、必需软链接、无法解析的依赖、
解析错误与未引用候选。`safe_to_prune` 固定为 `false`。

工具按 chroot 语义处理绝对软链接。例如目标 `/lib -> /usr/lib` 始终解释为
所扫描 rootfs 内的 `usr/lib`，不会误读分析机的 `/usr/lib`。
它区分可向子依赖传递的 RPATH 与仅作用于直接依赖的 RUNPATH，并检查 ELF 架构一致。

使用本次保存的完整静态分析入口清单复现：

```bash
python3 tools/elf_audit.py --rootfs /path/to/extracted/rootfs \
  --profile docs/evidence/dependency-profile.json \
  --strict --output dependency-report.json
```

`--profile` 中的目录均为目标 rootfs 内的绝对路径。另加命令行 `--entry`、
`--dynamic-root` 或 `--library-dir` 会追加到清单，便于纳入后续的本机编译入口。

### 明确的限制

- 静态闭包不涵盖 `dlopen`、NSS、PAM、WebAPI、服务商插件和运行时构造的路径。
- 不模拟 `ld.so.cache`、装载器配置、符号抢占和运行时动态库搜索选择；可通过
  `--library-dir` 补充已确认的目标搜索路径。
- `$LIB`、`$PLATFORM`、相对搜索目录和未知替换变量产生警告，不使用宿主环境猜测。
- 符号清单显示动态符号原名；GNU 符号版本兼容性仍需 `readelf -V` 等复核。
- 未引用候选可能包含只在某个云服务、错误恢复或升级路径中使用的代码。
- 部分二进制分析结果不能替代 ARM64 飞牛安装、真实云账号同步及长时间运行验证。

## 验证与裁剪准入

另完成了真实 DSM 7.3 SDK 的 **x86_64 编译门**：两个维护的 C++ 入口均通过
`-std=c++17 -DNO_PROTO` 的语法检查；`native-share-init.cpp` 链接 `libsynocore` 成功；
修改后的 `native-ui-entry.cpp` 链接 `libsynohtmlhandler`、`libdsm`、`libjson` 成功。
新增 JSON 参数赋值会直接使用 `Json::Value`，链接器必须显式加入 `-ljson`。
检查过程发现了遗漏该选项时真实发生的 `DSO missing from command line`，补齐后通过。
该门验证头文件和链接接口，不等同于 ARM64 FPK 实装。生成的 x86_64 检查程序没有执行，
也不随源码分发。细节见 [sdk-build-check.json](evidence/sdk-build-check.json)。

运行 `python3 -m unittest discover -s tests -p test_elf_audit.py -v`。
测试以 GCC 生成真实的最小 ELF，覆盖正常导入/导出、目标根绝对软链接、SONAME 链、
动态插件根、缺失依赖与 strict 退出码、错误架构、截断 ELF、无节头符号恢复、
RPATH/RUNPATH 传递差异、缺失解释器及 JSON 清单。当前 11 项通过。

静态审计后，应在 ARM64 飞牛保存实际进程的 `/proc/<pid>/maps`，并针对首次启动、
目录选择、三家云端授权、令牌刷新、双向/单向同步、冲突、删除、加密、断网恢复、
重启及升级迁移收集文件访问与进程启动记录。原始日志应留在私有目录，分享前脱敏。
只有被静态和动态证据共同覆盖的清单才能用于生成精简 rootfs。保持已验证版本可回退。
