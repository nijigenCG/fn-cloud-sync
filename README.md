# fn-cloud-sync：原业务保留的 Rust 宿主移植

代码版本 **0.2.2-rust.2**；fnOS manifest 版本 **0.2.2**。基线为 [nijigenCG/fn-cloud-sync](https://github.com/nijigenCG/fn-cloud-sync) 提交 `96d529af900b3635c31fc247c800071205477a34`，原厂组件固定为 Cloud Sync ARMv8 **2.7.3-2721** 与 DSM DS223 **7.3.2-86009**。

本版纠正上一轮 `0.3.0-dev.1` 独立引擎造成的服务商、旧任务、加密和界面兼容缺失。开发以原版行为为基线：公开的宿主 C++、生命周期与构建业务逐项迁移到 Rust；原厂云端业务文件、授权流程、同步引擎、任务数据库、加密格式、WebAPI 和前端继续完整保留。

**这是功能保留的迁移中间版本。原厂闭源业务及 DSM 必要库尚未全部翻译为 Rust，完整纯 Rust 最终目标仍未达成。** 当前运行包仍包含原厂引擎、DSM WebAPI、synonode、Redis、nginx 与相应库。源码中的 Rust 宿主不会把这些能力替换成精简 provider 列表。

## OneDrive、Google Drive、百度与其他服务商

它们继续走原厂实现。打包器会检查整个 Cloud Sync 包逐文件保留，并要求原 24 项默认服务商数组与 61 项 WebAPI 方法声明不变。实际可用服务仍由原 `get_available_clouds` 动态发现；历史 ID、OAuth 分支和已有任务映射一并保留。

| 原版服务商/变体 | 本版处理 |
| --- | --- |
| Microsoft OneDrive / OneDrive for Business / SharePoint | 保留原 `od_v1` / `od_v1_business` / `spo` 入口、原协议与原授权代理 |
| Google Drive / Google Shared Drive | 保留原 `gd` / `gsd` 入口、共享盘及原生文档相关原厂路径 |
| 百度网盘 | 保留原 `bd`、BaiduAPI/BaiduWrapper、原分片与授权逻辑 |
| Dropbox / Team Space、Box、WebDAV、S3、B2 等 | 保留原包全部业务，不采用上一版的四类型白名单 |
| Azure、Google Cloud Storage、阿里云、腾讯云、京东云、OpenStack 等 | 保留原默认条目、过滤器及实现；当前可用性仍由原发现机制决定 |

用户已确认旧版的 OneDrive、Google Drive、百度可用。在飞牛 ARM64 的隔离环境中已验证原版服务商查询、连接列表、SSO 与测试任务库升级回退。真实云账号、生产任务和独立 App Center 安装仍待验收。

## 已迁移的项目源码

| 原模块 | Rust 对应 |
| --- | --- |
| `src/common.cpp` | `src/common.rs`：文件、NSS 身份、子进程、HTTP 和字节处理 |
| `src/gateway.cpp` | `src/gateway.rs`：原 SSO、单次票据、Cookie 与受控 worker |
| `src/configure.cpp` | `src/configure.rs`：原目录发现、挂载、存量映射和 DSM 初始化 |
| `src/runtime.cpp` | `src/runtime.rs`：原运行时安装、持久目录保留、进程启停与监督 |
| `fnos/.../cmd/*` | `src/lifecycle.rs`：保持原生命周期，平台薄入口转交同包 Rust ELF 分派 |
| 三个 C/C++ 兼容入口 | `src/bin/compat-helper.rs`：包状态查询及原 SDK ABI 调用 |
| Python 构建/验签调用/依赖审计 | `xtask/src/*`：Rust staging、SDK 验签调用、ELF 闭包与源码打包 |

`compat-helper` 调用的原厂库仍是原厂二进制。FFI 适配不计入库体 Rust 翻译完成度。项目正常编译不使用 C++、Python、Node 构建程序；外部差分验证会编译固定的原 C++ 参考代码。fnOS 的九个生命周期入口由打包器生成两行 Bash 转接，执行同包 `cmd/cloudsync-hook` Rust 程序；转接没有业务逻辑。预安装和升级时不依赖尚未安装的新宿主。这些平台脚本仍属于完整运行时的非 Rust 部分，当前不声明所有可执行入口已经纯 Rust。

## 保持的安装与数据合同

应用 ID `cloudsync-native`；共享名 `CloudSyncNative`；状态目录 `/var/lib/cloudsync-native`；管理端口 `15132`；网关 `fnos-sso.sock`；服务 `cloudsync-native-runtime.service`。沿用原 `fnos-storage.json`、`volume/@cloudsync`、原 rootfs 持久目录和原账户初始化。没有新增独立任务库或要求重建所有连接。

仍使用原单应用入口 `/?launchApp=SYNO.SDS.DSCloudSync.Instance`。Rust 版本不引入新的管理 UI 或新的服务商授权界面。

## 编译

需要 Linux GNU/glibc 和 Rust 1.100.1。生产产物禁止 `gateway-test-sandbox` feature。ARM64 也使用 GNU 目标，保留原 NSS 行为和 DSM 动态加载边界。

```bash
cargo build --locked --release -p cloudsync-native
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
./target/release/cloudsync-native --version
./target/release/cloudsync-native --build-profile
```

源码 ZIP 不含原厂二进制和用户数据。官方输入获取、签名校验、Rust staging、fnpack 与差分复现见 [BUILD.md](BUILD.md)。

## 阅读顺序

[REQUIREMENTS.md](REQUIREMENTS.md) → [docs/FEATURE_MATRIX.md](docs/FEATURE_MATRIX.md) → [docs/VALIDATION.md](docs/VALIDATION.md) → [HANDOVER.md](HANDOVER.md)。

逐函数宿主差分见 `docs/evidence/HOST_PARITY.md`；原厂服务商材料见 `provider-preservation.json`；局部反编译及 ABI 审查见 `DECOMPILATION_REVIEW.md`。`docs/history/0.2.1/` 保存原版说明，历史的成功记录不能直接用作新 Rust 版本验收结果。
