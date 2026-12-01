# 原厂业务反编译与 Rust ABI 核验

核验日期：2026-12-01。版本：`0.2.2-rust.1`。业务输入：Cloud Sync ARMv8 `2.7.3-2721`。

本轮实际完成了六个原厂函数的局部反编译、动态符号地址核对和常量回读。六个函数的运行实现仍由原厂 ELF 提供；对应 Rust 业务函数体尚未完成。原厂 `SYNO.CloudSync` 的 61 个 API 声明和实现整体保留，不能把这六段分析计为 61 个方法已翻译。

## 输入、工具与可复核材料

| 项目 | 实测值或材料 |
| --- | --- |
| 输入 ELF | `package.tgz/lib/SYNO.CloudSync.so`，5,176,208 字节 |
| ELF SHA-256 | `db40f9c1e6f1270b2cfffc3c55e3331501541a96b367780edd926357713f9aa1` |
| 解码架构 | AArch64 little-endian 64 bit |
| 反编译器 | Ghidra 12.2 PUBLIC，Temurin JDK 25.0.5.1+2 |
| 全局分析 | 配置 180 秒超时；日志累计 199 秒并明确报告未完成 |
| 外部模块导入 | 0 个额外文件；622 个外部符号尚未解析 |
| 选定函数 | `decompileCompleted()` 成功 6 个，输出保存在 `decompiled/*.c.txt` |
| 地址核验 | 对固定 ELF 执行 `readelf -sDW`，经 `c++filt` 比较符号名、地址、大小 |
| Ghidra image base | `0x100000`；下表 ELF 地址加此值等于伪代码头部地址 |
| 机器可读证据 | [decompiled/manifest.json](decompiled/manifest.json)、[summary.txt](decompiled/summary.txt)、[日志](decompiled/ghidra-run.txt) |

Ghidra 识别到的 10,010 个函数包含工具识别结果；这个数字不表示已经逐函数核验。全局分析超时后，后置脚本仍成功导出所选六个函数；这两种状态分别记录在 manifest 中。

所有伪代码保持原始输出，带 `undefined` 类型、编译器临时变量、虚表偏移、推断失真及警告。`OneDriveGetDefaultDrive.c.txt` 特别包含类型传播未收敛警告。局部伪代码不能直接当作正确 C++ 源码编译，也不能直接机械替换为 Rust。源码 ZIP 中的 `.c.txt` 和 `.java.txt` 仅作为离线分析资料，不参与产品构建。

工具来源：[Ghidra 官方发行页](https://github.com/NationalSecurityAgency/ghidra/releases/tag/Ghidra_12.2_build)、[Temurin 官方发行页](https://github.com/adoptium/temurin25-binaries/releases/tag/jdk-25.0.5.1%2B2)。工具归档 SHA-256 已写入 manifest；这些开发分析工具不进入应用运行包。

## 六个函数的真实定位

| 伪代码文件 | 原厂符号，省略长模板参数 | ELF VA | 符号字节数 |
| --- | --- | --- | ---: |
| [GetAvailableClouds.c.txt](decompiled/GetAvailableClouds.c.txt) | `CloudSyncHandle::GetAvailableClouds()` | `0x1189a4` | 4,632 |
| [BaiduSliceUpload.c.txt](decompiled/BaiduSliceUpload.c.txt) | `BaiduAPI::SliceUpload(...)` | `0x1b9ea0` | 4,060 |
| [GoogleUploadFile.c.txt](decompiled/GoogleUploadFile.c.txt) | `GD_Transport::UploadFile(..., ManagedStreamReader*, ...)` | `0x20fca0` | 2,372 |
| [GoogleDownloadFromURL.c.txt](decompiled/GoogleDownloadFromURL.c.txt) | `GD_Transport::DownloadFromURL(...)` | `0x209190` | 2,108 |
| [OneDriveGetDefaultDrive.c.txt](decompiled/OneDriveGetDefaultDrive.c.txt) | `OneDriveV1Protocol::GetDefaultDrive(...)` | `0x29bbe4` | 2,348 |
| [OneDriveDownloadRemoteFile.c.txt](decompiled/OneDriveDownloadRemoteFile.c.txt) | `OneDriveV1Transport::DownloadRemoteFile(..., string, string, ...)` | `0x2356a0` | 1,468 |

完整 mangled/demangled 名称、原动态符号序号及每个伪代码文件摘要在 manifest 中。`GetDefaultDrive` 属于 `OneDriveV1Protocol`，不能误写成 `OneDriveV1Transport`。

## 服务商列表的原始行为

`GetAvailableClouds` 读取 `/var/packages/CloudSync/etc/available-clouds.conf`。这一文件路径、名称转换表和控制流来自固定 ELF；[selected-string-literals.json](decompiled/selected-string-literals.json) 保存了逐地址回读结果。回读使用 ELF 的 `PT_LOAD` 映射将虚拟地址转换为文件偏移，保留 Ghidra 和 ELF 两种地址。

当前能直接观察到的控制流：构造原名称转换表、初始化 JSON 返回容器、检查配置文件是否存在；存在时读取 JSON，迭代输入项，查找转换表并追加已识别项；不存在时进入成功返回分支。未知名称没有进入追加分支。顺序来自输入迭代；没有观察到返回前排序或去重。具体 JSON 字段参数在当前反编译输出中存在缺失，返回包结构还需要结合 API 调用轨迹和反汇编补证。

已从 ELF 验证的关键映射包括：

| 配置中的原名称 | 前端标识 |
| --- | --- |
| `google_drive` | `gd` |
| `google_shared_drive` | `gsd` |
| `baidu_cloud` | `bd` |
| `microsoft_onedrive` | `od_v1` |
| `microsoft_onedrive_business` | `od_v1_business` |
| `microsoft_sharepoint` | `spo` |

其他名称及映射常量均保留在原始资料中。原前端 `get_available_clouds` 非空结果优先、空结果采用原默认列表的行为也保持。默认 24 项、OAuth 分支 32 项和全部历史标识分别计数，不能互相替代，也不能根据默认项数量推断今天每项都能在线授权。

后续翻译应对比文件缺失、空数组、正常名称、未知名称、重复名称、混合大小写、畸形 JSON、读取失败等输入的原响应。现阶段没有用新 Rust 服务商白名单替换这个行为。

## 百度分片上传：已恢复的状态顺序

`BaiduAPI::SliceUpload` 的参数顺序可由导出签名确认：两个 `string const&`、`TransferReader&`、`unsigned long`、`unsigned int`、一个 `string const&`、`int`、输出 `string&`、`ErrStatus&`。参数 4、5 原样传给 `ConnectSliceUpload`；其精确单位和边界还需要继续分析下层函数，暂不强行命名为“偏移/长度”。

常量回读确认目标地址为 `https://d.pcs.baidu.com/rest/2.0/pcs/superfile2`，请求项包括 `method=upload`、`access_token`、`type=tmpfile`、`path`、`uploadid`、`partseq`。token 来自第一个字符串参数；路径通过对象内字符串与第二个字符串参数构造；`uploadid` 来自第六个参数；`partseq` 来自第七个参数的十进制字符串。路径前缀、编码、表单传输方式需要在下层及调用者中核实。

函数直接调用链与错误分支如下：

1. `ConnectSliceUpload` 执行传输并取得 CURL 状态及响应。
2. `DSCSHttpProtocol::CurlError` 判断传输错误；失败进入日志与返回零分支。
3. `ParseServerErrno` 将 HTTP/服务端错误映射到原 `ErrStatus`。
4. 只有错误码为零时才调用 `ParseSliceUploadResponse` 写回输出字符串。
5. 响应解析失败设置 `-700` 和 `failed to parse meta`，其余失败保留此前映射；成功返回非零。

这段代码包含原服务商请求契约、解析顺序和业务错误码。用“任意上传返回 2xx 就成功”的简化实现会丢失这些行为。下一步的原函数地址已核实：`ConnectSliceUpload=0x1afec0/1792`、`ParseServerErrno=0x1ae480/1408`、`ParseSliceUploadResponse=0x1aeda0/752`。数字为 ELF VA/字节数；这些下层函数尚未在本轮导出完整伪代码。

## Google Drive 上传与下载

### `UploadFile` 的断点状态

所选重载接收 `ConnectionInfo`、`ManagedStreamReader*`、续传偏移、上传 URL、输出远端标识、输出远端元数据和错误对象。它先检查 CURL 句柄，调用 reader 虚方法定位到偏移，再调用 reader 的另一虚方法取得文件大小。这里的方法语义由调用、日志和后续用法共同推断；虚表完整定义尚未恢复。

原逻辑区分以下状态：

| 条件 | 本段明确设置的错误码 |
| --- | ---: |
| CURL 句柄为空 | `-9900` |
| 续传定位失败 | `-800` |
| 获取大小失败且取消标志未置位 | `-400` |
| 获取大小期间或传输后确认取消 | `-10` |
| CURL 返回码 42，未走主动取消分支 | `-800` |
| 下层错误处理失败，HTTP 400 | `-1600` |
| 下层错误处理失败，HTTP 404 且偏移非零 | `-800` |
| 续传完成响应 JSON 或标识解析失败 | 调整为 `-800` 并附加原续传提示 |

之后设置原 CURL 基础选项、限速虚方法结果、reader 回调、进度/取消回调、Authorization 和长度/范围头。偏移为零与非零走不同范围头分支。传输结果经 `HandleError`，再经 `ParseResponseAsJSON`、`FillFileIndicator`、`FillFileMetadata`，成功才交出远端标识与元数据。当前输出的部分 C++ 成员调用参数被反编译器错误重建；不能照抄 `FillFileIndicator` 的推断原型。

### `DownloadFromURL` 的文件与错误语义

参数包括连接信息、URL、本地目标、续传偏移、进度总量和错误对象。函数以 `ab` 打开目标，设置写文件回调、响应头回调、认证、可选 Range、进度/取消信息以及重定向相关选项。文件打开和关闭失败都进入原错误路径。写回调报告本地磁盘写入失败时，函数设置 `-410` 与原磁盘错误说明。

在 `HandleError` 返回失败且 CURL 状态为零后，本段还有精确 HTTP 分支：404→`-550`，401→`-110`，403 且现有错误为 `-9900`→`-520`，400→`-9900`，416 且续传偏移非零→`-800`。403 已有其他具体错误时保留原错误。所有失败路径都会处理本地文件及 headers 的释放；恢复成功还要求 `fclose` 成功。

下一批必须跟踪 `GD_Transport::HandleError=0x207624/7020`、`UploadMetadataAndCreateTransferSession=0x20c344/3028`、reader、`HeaderConstructor`、重试包装函数和暂停/恢复标志。当前两段控制流尚不足以替换 Google Drive 整条任务执行链。

## OneDrive 账户与下载

### `OneDriveV1Protocol::GetDefaultDrive`

参数为请求 URL、输出 `IdentitySet`、输出 `Quota` 和 `Error`。可确认的请求头包含对象中的 Bearer token 和 `User-Agent: Mozilla/5.0`。URL 来自调用参数；这段函数没有提供把所有账户端点统一替换成某个新地址的依据。

调用 `DSCSHttpProtocol::HttpConnect` 后，函数把响应 header 交给原错误对象，调用 `HasError`，依次调用 `IdentitySet::SetIdentitySet` 和 `Quota::SetQuota`。任一结构解析失败设置嵌套 `ErrStatus` 的 `-700` 和 `parse error`。当 quota 解析已成功、total 或 used 为负时，它会记录原请求 ID、日期和 quota 信息，仍保留此前的成功结果。后续翻译不能未经对照把这个日志分支改成硬失败。

`HttpConnect` 的枚举参数、选项结构、响应/错误结构和 quota 字段类型仍有推断成分；`Type propagation algorithm not settling` 警告已保留。下一步需复核 `DSCSHttpProtocol::HttpConnect=0x26ca30/3892`、原 error/identity/quota 方法及默认盘 URL 的上层构造。

### `OneDriveV1Transport::DownloadRemoteFile`

所选路径重载创建原 `OneDriveV1Protocol`、`Error`、进度结构和两份元数据，设置取消标志、超时、token 及 URL root。URL root 来源为 transport 虚方法，不能在 Rust 中静默固定成个人 OneDrive 根路径。

传输顺序为 `GetItemMetaByPath(remote_path)`，取得标识后再调用 `DownloadItem` 写入本地目标。元数据查询和下载失败分别保留原日志与错误分支。函数结束前从原 OneDrive 错误对象复制数值错误、说明和 JSON 扩展数据到 `ErrStatus`；成功路径也经过这一复制。原进度锁、对象生命周期和取消指针仍需随原状态机一起移植。

已定位 `GetItemMetaByPath=0x29cd00/2112`、`DownloadItem=0x2a7860/5260`、`DownloadItemByLocation=0x2a7680/476`。个人盘、企业盘、SharePoint 的上层路由及 token 更新不能由这个单独路径重载代表。

## 61 个 API 的交接跟踪

[api-port-status.json](api-port-status.json) 为每个原 API 保留一条记录：原声明、权限属性、匹配到的候选 `CloudSyncHandle` 导出、ELF 地址和大小、当前 Rust 业务移植状态。61 项全部为 `preserved_original_vendor_implementation`；Rust 业务方法完成数是 **0**。

这份表的候选关联来自方法名和导出名对应，`HandleAction` 的实际分派尚未在本轮反编译；表内明确写出这一限制。特殊名称也有显式对应，例如 `list_conn`→`ListConnection`、`get_conn_auth_info`→`GetConnectionAuthInfo`、`get_selective_folder_list`→`GetSelectiveFolderListRegular`。不能把候选符号表误报成已验证的 61 条运行调用轨迹。

继续工作时先补 `CloudSyncHandle::Process=0x11d6f0/812` 和 `HandleAction=0x11ce50/2200`，验证 API 名称、鉴权与实际方法的分派边，再追各方法的数据库、daemon IPC、服务商 transport 和错误处理。业务范围必须包含原授权、连接、任务、同步方向、选择性同步、计划、限速、暂停/恢复、删除、日志、加密和密钥导出；不能按实现方便程度移除入口。

## Rust 兼容入口 ABI 的实际验证

`src/bin/compat-helper.rs` 已翻译原三个短入口的宿主调用逻辑。原 DSM 构造、HTML 渲染和共享目录数据库库体仍被加载执行。每个目标原库先检查固定 SHA-256，再通过同一个已打开文件描述符 `dlopen`，保持核验对象与加载对象一致。

SDK 头文件编译得到 `WebMan=672` 字节/align 8、`HtmlHandlerV2=24` 字节/align 8。x86_64 探针实际运行；AArch64 使用官方 GCC 12.2 编译并读取目标文件数据常量，未在 ARM64 CPU 上执行。详情见 [compat-helper-abi.json](compat-helper-abi.json) 和 `tests/fixtures/abi-sizes.cpp.txt`。

五个 C++ 构造/调用/析构入口使用 `extern "C-unwind"`。Rust Reference 对 foreign exception 跨 `C` ABI 和跨 `C-unwind` ABI 的行为有明确区分；release 的 `panic=abort` 配置仍不能使普通 `C` 外部异常边界获得定义行为。参考：[Rust Reference — Unwinding](https://doc.rust-lang.org/reference/items/functions.html#unwinding)。

本轮建立了独立 C++ DSO 和 Rust 探针，用相同的“正常返回/抛出未捕获 C++ 异常”检查入口终止语义：

| 探针 | 正常路径 | 抛出路径 |
| --- | --- | --- |
| 原方式 C++ reference | exit 0 | SIGABRT 6 |
| Rust `panic=abort`、保留 DSO | exit 0 | SIGABRT 6 |
| Rust `panic=unwind`、保留 DSO | exit 0 | SIGABRT 6 |

早期 Rust Drop 调用 `dlclose` 的版本在 `panic=unwind` 抛出路径得到 SIGSEGV 11；异常对象还可能引用 DSO 内的 typeinfo/析构代码，提前卸载会破坏其生命期。当前 helper 将 loader 引用保留至一次性 CGI/helper 进程退出，匹配原程序 `DT_NEEDED` 的映射生命期。旧失败结果保存在 [abi-unwind-before.json](abi-unwind-before.json)，修复后的 6/6 结果保存在 [abi-unwind-after.json](abi-unwind-after.json)。

这个测试确认的是所记录 x86_64 工具链上的合成探针终止结果。日志和栈展开清理轨迹存在差异，实际 DSM 方法、ARM64 异常、真实 HTML 输出和完整动态加载路径都没有由这个探针验证。`abi-unwind-after.json` 内的 helper 摘要 `f5919bc354f1b1a3889512926f0681385c4c5c9e0018e8983d650ff9d81754ce` 对应异常修复完成时的源码审查快照；后续入口信号修复没有修改该历史记录，也没有把合成探针改写成新版 DSM 调用测试。

### 后续入口信号修复的独立审查

异常探针之后，helper 加入了 `src/process_signals.rs` 的入口信号恢复。原三个短 C/C++ 入口没有像原 C++ 宿主那样主动忽略 SIGPIPE；Rust 标准运行时初始化会改变该信号的处理方式。当前实现利用 ELF `.init_array` 初始化函数记录 Rust 运行时初始化前的 `sigaction`，在 helper 分派开始时恢复，保留进入程序时的 `SIG_DFL` 或 `SIG_IGN`。包状态 helper 启动原 `cloud-sync-starter` 时也通过 `pre_exec` 恢复当时的处理方式。

本段源码审查确认：初始化函数只通过原始指针写入 `MaybeUninit<sigaction>`，没有创建未初始化 Rust 引用；初始化函数为唯一写方，Release/Acquire 标志控制读取；初始化期间没有分配、格式化或主动使用 TLS；恢复失败会使入口报错。GNU ELF 的初始化和链接保留顺序仍需结合实际产物检查。`pre_exec` 中只做 `sigaction` 和失败 errno 转换，需与实际子进程继承测试一起验收。

`compat-helper-abi.json` 分别记录历史异常审查源码摘要和当前静态审查源码摘要；后一项的更新只说明检查了哪些源文件。SIGPIPE 的真实 DEFAULT/IGNORE 继承、`.init_array` 执行顺序、构建产物结果应以本轮独立信号测试报告为准，不能从前述 6/6 异常用例推导。

## 复现反编译与 ABI 探针

先按 `BUILD.md` 验证和提取原输入。以下分析命令中的目录变量由调用者设置为自己的已校验路径；生成目录应与源码、真实任务数据分开。

```bash
mkdir -p .tmp/review/scripts .tmp/review/project .tmp/review/decompiled
cp docs/evidence/decompiled/ExportSelected.java.txt .tmp/review/scripts/ExportSelected.java
cp docs/evidence/decompiled/selected-functions.tsv .tmp/review/selected-functions.tsv

"$fncs_ghidra/support/analyzeHeadless" .tmp/review/project CloudSyncReview \
  -import .tmp/spk-2721/package/lib/SYNO.CloudSync.so \
  -analysisTimeoutPerFile 180 \
  -scriptPath .tmp/review/scripts \
  -postScript ExportSelected.java .tmp/review/decompiled .tmp/review/selected-functions.tsv

readelf -sDW .tmp/spk-2721/package/lib/SYNO.CloudSync.so | c++filt
```

本轮分析 JVM 为已记录的 JDK 25；需让 Ghidra 使用对应 JDK。不同预算、缓存或工具版本可能改变伪代码排版和推断名称，应比较输入 hash、函数地址及控制流，保留新运行的日志。

合成异常 fixture 的可读源在 `ffi-unwind-fixtures/`。它们作为测试资料保存，产品构建不会编译 C++：

```bash
mkdir -p .tmp/ffi-review
cp docs/evidence/ffi-unwind-fixtures/fixture.hpp.txt .tmp/ffi-review/fixture.hpp
cp docs/evidence/ffi-unwind-fixtures/fixture.cpp.txt .tmp/ffi-review/fixture.cpp
cp docs/evidence/ffi-unwind-fixtures/reference.cpp.txt .tmp/ffi-review/reference.cpp
cp docs/evidence/ffi-unwind-fixtures/probe-retained.rs.txt .tmp/ffi-review/probe.rs

g++ -std=c++17 -fPIC -shared .tmp/ffi-review/fixture.cpp -o .tmp/ffi-review/libforeign-fixture.so
g++ -std=c++17 .tmp/ffi-review/reference.cpp -L.tmp/ffi-review \
  -Wl,-rpath,'$ORIGIN' -lforeign-fixture -o .tmp/ffi-review/cpp-reference
rustc --edition=2021 -C panic=abort .tmp/ffi-review/probe.rs -o .tmp/ffi-review/rust-abort
rustc --edition=2021 -C panic=unwind .tmp/ffi-review/probe.rs -o .tmp/ffi-review/rust-unwind

.tmp/ffi-review/cpp-reference
.tmp/ffi-review/cpp-reference throw
.tmp/ffi-review/rust-abort .tmp/ffi-review/libforeign-fixture.so return
.tmp/ffi-review/rust-abort .tmp/ffi-review/libforeign-fixture.so throw
.tmp/ffi-review/rust-unwind .tmp/ffi-review/libforeign-fixture.so return
.tmp/ffi-review/rust-unwind .tmp/ffi-review/libforeign-fixture.so throw
```

抛出用例预期进程因信号终止，应由测试父进程分别记录退出码/信号；不要用串联成功退出条件跳过后续用例。更换编译器或库后需要保留新的实测记录。

## 后续替换的完成门槛

每次替换应提交：固定输入 ELF 与地址范围、所依赖结构/枚举/虚表的证据、分支及错误码表、对应 Rust 方法、与原实现相同输入的差分结果、真实账号场景记录以及旧任务数据的恢复结果。新的 HTTP 实现还必须覆盖原超时、取消、限速、OAuth 刷新、分页、断点、冲突、错误分类和重试状态。

原函数或原库只有在其全部调用方及业务回归完成后才能从运行目录中删除。原有 OneDrive、Google Drive、百度及其他服务商实现继续保留，防止下一阶段再次发生业务入口存在、传输与恢复行为缺失的回退。
