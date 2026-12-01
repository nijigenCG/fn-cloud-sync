# 原版业务实现可获得程度：只读核验

核验基线：原始 Git 对象 `96d529af900b3635c31fc247c800071205477a34`，即本仓库 0.2.1 合并提交。核验日期：2026-11-30。本记录区分可逐项翻译的源码、需要反编译的原厂模块，以及尚缺少的行为样本。本次没有执行原厂二进制，也没有重新下载文件。

## 可以直接按源码移植的部分

| 原始材料 | 可确认的内容 | 边界 |
|---|---|---|
| `src/common.cpp`、`configure.cpp`、`gateway.cpp`、`runtime.cpp` | 本项目自身的文件安全检查、配置迁移、网关票据、DSM 登录桥接、进程监督、挂载与启动顺序 | 源码调用的原厂程序仍是外部业务依赖 |
| `lab/native-ui-entry.cpp`、`native-share-init.cpp`、`native-package-status.c` | 原厂入口适配、共享目录初始化调用及包状态兼容逻辑 | SDK 函数声明可以读取；函数体需要检查相应原厂共享库 |
| fnOS manifest、生命周期脚本、`nginx.conf`、`sso.html`、`sso.js` | 安装升级路径、代理规则、一次性票据消费流程、进入原厂应用的前端入口 | 需要保留原始应用 ID、数据路径、接口与权限语义 |
| `lab/build-fnos-app.py`、`lab/synoarchive.py`、`tools/*` | 构建与提取编排、哈希校验、静态 ELF 分析、裁剪策略 | `synoarchive.py` 调用 `libsynocodesign.so.7`；原厂归档验证和解包算法未包含在 Python 中 |
| 已解包的 `app/dscs_package.js`、`app/core.js`、`etc/*`、原厂 hook 脚本 | 原厂前端的服务商名称、向导、参数、状态码、配置、筛选规则与脚本调用 | 这些文件存在于本地已验包目录，未作为原仓库源码跟踪；前端仍通过原厂 WebAPI 调用业务实现 |

`dscs_package.js` 中可以直接确认 `gd → google_drive`、`gsd → google_shared_drive`、`bd → baidu`、`od/od_v1 → onedrive`、`od_v1_business → onedrive_business`。前端包含原始 OAuth 向导及 WebAPI 调用。完整传输引擎、冲突状态机和加密文件格式需要继续检查 ELF。

原版 `runtime.cpp` 会启动 `synotokenmgr`、`synocgid`、`synotaskmgr`、`redis-server`、`synoscgi`、`synonode`，再启动 `cloud-sync-starter --start`。原版构建脚本把 Cloud Sync 的整个 `package.tgz` 提取到 `/var/packages/CloudSync/target`。这些位置直接说明了宿主适配层与业务程序的关系。

## 需要反编译并逐项验证的原厂模块

本地文件已按 SHA-256 重验，与原始 evidence 中的同名记录一致：

| 模块 | 字节数 | SHA-256 | 继续工作的范围 |
|---|---:|---|---|
| `lib/SYNO.CloudSync.so` | 5,176,208 | `db40f9c1e6f1270b2cfffc3c55e3331501541a96b367780edd926357713f9aa1` | 61 个 WebAPI 方法、服务商协议、配置数据库、密钥和加密相关函数 |
| `sbin/syno-cloud-syncd` | 6,640,491 | `a111306af68d14960f3a77a3c178c93d7cfa615f1962a647e2bb60680441e12e` | 同步事件、冲突、队列、恢复、后台轮询、调度、传输协调 |
| `bin/cloud-sync-starter` | 1,093,816 | `807e0406587a41cbe2fe2e73f851dd25e66765ddd2ba29894dccae53bcb74c3c` | 原厂启动、状态查询、设置和后台协调 |
| `app/cloudsync.cgi` | 284,576 | `9ede58ba06fe148ad8a1278173451744995d7bc2cf2388e17316ab728653fc31` | 授权回调及页面行为，已有少量历史反汇编记录 |
| `app/dscs_package.js` | 406,653 | `7f5d26439958438d69c61abbf9b5af0e9b73742c0f306b9e596d25c81d02a44a` | 原厂前端源码形式的接口线索；需与上述模块交叉核对 |

当前本地根目录为：

```text
/workspace/scratch/fd5848418362/fn-cloud-sync/.tmp/spk-2721/package/
```

复核使用仓库已有 `tools/elf_audit.py::read_elf(..., symbols=True)` 从 ELF 动态表读取导出，未执行 ELF。`SYNO.CloudSync.so` 有 5,265 个动态导出条目；在导出的 `STT_FUNC` 名称中，`BaiduAPI/BaiduWrapper` 匹配 75 项，`GD_Transport` 匹配 72 项，`OneDriveV1Transport` 匹配 27 项。这是精确字符串筛选计数，不等于对应服务商的完整函数总数。

已定位的反编译入口示例；下表地址为该哈希 ELF 中的符号虚拟地址，大小为符号字节数：

| 原始导出函数（省略参数） | 地址 | 大小 |
|---|---:|---:|
| `BaiduWrapper::RefreshAuthToken` | `0x1bda74` | 608 |
| `BaiduWrapper::ListRemoteSubitems` | `0x1bf750` | 3,208 |
| `BaiduAPI::SliceUpload` | `0x1b9ea0` | 4,060 |
| `GD_Transport::UploadFile`，ManagedStreamReader 重载 | `0x20fca0` | 2,372 |
| `GD_Transport::DownloadFromURL` | `0x209190` | 2,108 |
| `OneDriveV1Transport::RefreshAuthToken` | `0x234e84` | 2,076 |
| `OneDriveV1Transport::ListRemoteSubitems` | `0x2368f4` | 4,456 |
| `Base64AES256Encrypt` | `0x3332f0` | 824 |
| `Base64AES256Decrypt` | `0x333630` | 784 |
| `GetEncryptKeyInfo` | `0x334ca0` | 1,224 |
| `ConfigDB::Initialize` | `0x2d7e00` | 816 |

`syno-cloud-syncd` 中可静态读取 `BaiduPullEventHandler`、`BaiduPullEventByListHandler`、`OneDriveV1PullEventHandler` 等 RTTI/日志字符串，也能定位 `gd-transport.cpp`、`baidu-api.cpp` 和原始服务商 URL 字符串。字符串与符号提供定位依据；控制流、参数约束、错误转换、重试策略、数据格式仍需反编译和运行对照。

`SYNO.CloudSync.so` 与 daemon 都导入 libcurl、SQLite 和 OpenSSL 的相应接口。导入包括 AES-128-CBC、AES-256-CBC、`EVP_BytesToKey`、RSA、HMAC、SHA/MD5 及 SQLite prepared statement 调用。算法名无法确定每种文件的实际加密格式、KDF 参数、IV/盐、密钥封装、padding 或历史兼容分支。

DSM 相关动态依赖需要按实际调用继续拆分：WebAPI 分派、认证、ACL、共享目录、配置数据库、通知、存储和任务管理等。`elf-dependency-report.json` 的静态可达性不能证明动态加载的组件可安全删除。

## 当前仍缺少的行为样本

1. 61 个原厂 API 的完整请求、成功响应、错误码、字段可选性和状态迁移样本。`cloudsync-api.json` 只记录方法名称、版本、鉴权标志及权限属性。
2. OneDrive、Google Drive、百度的真实首次授权、离线刷新、断网恢复、权限撤销和上传下载对照记录。历史进度文件也把这些实机验证列为未完成项。
3. 三种方向、远端删除、同名冲突、目录移动、Unicode 归一化、筛选和选择性同步、计划与限速、错误重试、断点续传的可重复测试轨迹。
4. 原版加密的已知明文/密文/导出密钥样本、跨文件大小边界样本及解密失败样本。需要据此验证位级兼容。
5. 原版业务数据库 schema、版本迁移及脱敏的真实任务数据库/恢复数据样本。本地检索到的 DSM 磁盘兼容数据库不属于 Cloud Sync 任务样本。

本地已存在 SPK、PAT、原厂 JS、SDK 和 ELF；材料缺口集中在完整函数恢复与行为样本。原始 `cloudsync-imports.json` 只记录 13 个 ELF 的外部未定义符号，不能用该文件中缺少服务商字符串推断服务商实现缺失。本次直接读取 ELF 导出后补上了上述服务商函数定位。

## 官方输入的固定来源

以下 URL 与预期哈希来自原始 `BUILD.md` 和 `sources/SHA256SUMS`。本次仅验证已存在的文件；没有声称这些 URL 当天重新下载成功。

| 输入 | 固定 URL | SHA-256 |
|---|---|---|
| Cloud Sync ARMv8 2.7.3-2721 | `https://global.synologydownload.com/download/Package/spk/CloudSync/2.7.3-2721/CloudSync-armv8-2.7.3-2721.spk` | `97da239d3ed6c2439bf49815668a4df2e5a9a0e45702bd175fbb6b1bf9182f59` |
| DSM DS223 7.3.2-86009 | `https://global.synologydownload.com/download/DSM/release/7.3.2/86009/DSM_DS223_86009.pat` | `7f8bd35b2b37873c17fa0f7294b295599d6c368a4847b47652a2ee556cac7a3f` |
| RTD1619B DSM 7.3 dev SDK | `https://global.synologydownload.com/download/ToolChain/toolkit/7.3/rtd1619b/ds.rtd1619b-7.3.dev.txz` | `7bcb3f4a853c10637b4870e80461a9d5add49afca5d4025f8092b67b3bcda544` |
| RTD1619B DSM 7.3 env SDK | `https://global.synologydownload.com/download/ToolChain/toolkit/7.3/rtd1619b/ds.rtd1619b-7.3.env.txz` | `b96a35e4493eedcaf4fe6ebb6eb47885f91c308a329ba84d94484a5334e9f18c` |

已重验的 SPK/PAT 当前分别位于旧工作目录 `.tmp/downloads/CloudSync-armv8-2.7.3-2721.spk` 与 `.tmp/downloads/DSM_DS223_86009.pat`；SPK 元数据与 payload 位于 `.tmp/spk-2721/meta/` 和 `.tmp/spk-2721/package/`。这些临时输入未纳入本源码交付包。

继续移植时，每个业务方法应记录原始 ELF 哈希、符号或地址范围、复原逻辑、Rust 对应方法、输入输出差分结果与剩余未知分支。仅实现公开云协议的一组新方法，无法作为该业务方法已完成逐项移植的证明。
