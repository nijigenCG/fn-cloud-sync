# 构建与复现：0.2.2-rust.2

## 目标与源码范围

部署目标为 ARM64 fnOS GNU/glibc。宿主沿用 NSS；兼容 helper 加载原 DSM GNU/C++ 库，故当前保真分支明确禁止 musl 目标。源码包附 Rust 1.100.1 配置与 Cargo.lock。首次构建需下载工具链和 Rust crates；未将整个 Cargo registry 放入源码 ZIP。

正常应用构建全部来自 Rust 源码。外部差分验证需要 C++ 编译器来运行固定原版参考实现；该参考代码不进入运行包。原厂运行时是目前保留的必要输入，尚未完成 Rust 库体替换。

## 本机编译与测试

```bash
cargo build --locked --release -p cloudsync-native
cargo build --locked --release -p cloudsync-port-xtask
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
./target/release/cloudsync-native --version
./target/release/cloudsync-native --build-profile
```

正式 host 必须显示 `production`。`gateway-test-sandbox` 只用于独立测试，打包器会拒绝带该标记的二进制。真实 gateway/configure/runtime 涉及原状态和系统权限，不能用生产目录进行开发测试。

原 C++ 与 Rust 的249输入差分复现命令见 `docs/evidence/HOST_PARITY.md`。已记录的两处非法Unicode输入差异使比较器返回非零；不得通过删除失败样本制造全通过。

## ARM64 GNU 交叉编译

本轮使用官方已校验的 `ds.rtd1619b-7.3.env.txz` 内 GCC 12.2.0 作为链接器；Rust 代码由 rustc 编译。SDK 只负责标准目标链接设施，应用没有 C/C++ 源构建步骤。

```bash
rustup target add aarch64-unknown-linux-gnu --toolchain 1.100.1
mkdir -p .tmp/toolchain-arm64
tar -xJf .tmp/downloads/ds.rtd1619b-7.3.env.txz -C .tmp/toolchain-arm64
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$(pwd)/.tmp/toolchain-arm64/usr/local/aarch64-unknown-linux-gnu/bin/aarch64-unknown-linux-gnu-gcc" \
  cargo build --release --locked --target aarch64-unknown-linux-gnu -p cloudsync-native
```

生成 `target/aarch64-unknown-linux-gnu/release/cloudsync-native` 和 `cloudsync-compat-helper`。原生 ARM64 fnOS 可以在主机上直接使用 GNU Rust 工具链编译；必须核对目标库版本和发行环境。

`compat-helper` 固定 WebMan=672/align8、HtmlHandlerV2=24/align8，且校验实际原库 SHA256。当前资料来自固定 DSM 7.3 共享头文件及实际 ARM64/x86_64 编译常量。真实类调用、异常和 loader 全路径仍需目标机验证。升级 DSM 输入不能只改哈希跳过 ABI 复核。

## 官方输入

| 文件 | 官方固定地址 |
| --- | --- |
| CloudSync ARMv8 2.7.3-2721 | https://global.synologydownload.com/download/Package/spk/CloudSync/2.7.3-2721/CloudSync-armv8-2.7.3-2721.spk |
| DSM DS223 7.3.2-86009 | https://global.synologydownload.com/download/DSM/release/7.3.2/86009/DSM_DS223_86009.pat |
| ARM64 工具链环境 | https://global.synologydownload.com/download/ToolChain/toolkit/7.3/rtd1619b/ds.rtd1619b-7.3.env.txz |
| ARM64 SDK 开发库 | https://global.synologydownload.com/download/ToolChain/toolkit/7.3/rtd1619b/ds.rtd1619b-7.3.dev.txz |
| x86_64 SDK 开发库 | https://global.synologydownload.com/download/ToolChain/toolkit/7.3/broadwellnk/ds.broadwellnk-7.3.dev.txz |

放在 `.tmp/downloads/`，按 `sources/SHA256SUMS` 核对。`sha256sum --check --ignore-missing ../../sources/SHA256SUMS` 可检查已下载项；调用者还须确认其平台所需文件确实在。x86_64 主机使用 broadwellnk SDK 验签，ARM64 主机使用 rtd1619b SDK，不能加载另一架构库。

## Rust 调用原 SDK 验签并提取输入

以下为 x86_64 的示例。每次目标目录必须为空。原厂签名验证仍由 SDK 的 synoarchive API 完成，Rust 调用器先验证归档 SHA，并把同一打开的文件描述符交给 SDK。

```bash
mkdir -p .tmp/host-sdk .tmp/spk-2721/meta .tmp/dsm73/pat .tmp/fnos-vendor-relay/spk
tar -xJf .tmp/downloads/ds.broadwellnk-7.3.dev.txz -C .tmp/host-sdk
fncs_sdk_lib="$(pwd)/.tmp/host-sdk/usr/local/x86_64-pc-linux-gnu/x86_64-pc-linux-gnu/sys-root/usr/lib"

LD_LIBRARY_PATH="$fncs_sdk_lib" ./target/release/cloudsync-port-xtask sdk-extract \
  .tmp/downloads/CloudSync-armv8-2.7.3-2721.spk .tmp/spk-2721/meta spk \
  97da239d3ed6c2439bf49815668a4df2e5a9a0e45702bd175fbb6b1bf9182f59 \
  "$fncs_sdk_lib/libsynocodesign.so.7" INFO package.tgz scripts/start-stop-status

LD_LIBRARY_PATH="$fncs_sdk_lib" ./target/release/cloudsync-port-xtask sdk-extract \
  .tmp/downloads/DSM_DS223_86009.pat .tmp/dsm73/pat pat \
  7f8bd35b2b37873c17fa0f7294b295599d6c368a4847b47652a2ee556cac7a3f \
  "$fncs_sdk_lib/libsynocodesign.so.7" hda1.tgz packages/QuickConnect-armv8-1.0.9-0171.spk

LD_LIBRARY_PATH="$fncs_sdk_lib" ./target/release/cloudsync-port-xtask sdk-extract \
  .tmp/dsm73/pat/packages/QuickConnect-armv8-1.0.9-0171.spk .tmp/fnos-vendor-relay/spk spk \
  c1a5055bbef210662a1488b7a72842149f6782915a7cca1ea362c9d8356ebce1 \
  "$fncs_sdk_lib/libsynocodesign.so.7" package.tgz
```

ARM64 SDK 的 sysroot 目录名不同，按其实际目录调整 `fncs_sdk_lib`。三个解包成员包可能是 XZ 格式，不能根据 `.tgz` 后缀推断 gzip；Rust staging 按实际魔数选择解码器。

## 生成原业务完整保留的安装目录

```bash
cargo xtask package-stage . .tmp \
  target/aarch64-unknown-linux-gnu/release/cloudsync-native \
  target/aarch64-unknown-linux-gnu/release/cloudsync-compat-helper \
  ../fncs-stage-arm64
```

输出路径必须不存在。该命令：

1. 校验所有固定输入成员摘要及正式 ARM64 ELF；要求 host 具有 production 标记。
2. 保留原 93 项明确成员、16 个目录前缀和原厂包完整内容，不执行静态裁剪。
3. 只应用原版已有的 standalone/FileChooser 补丁，生成原厂逐文件前后清单、provider数组和61方法不变证明。
4. 将 Rust host/helper 放入原路径；在 cmd 中放置同包 Rust hook，生成九个仅转交执行的 Bash 入口，适配平台脚本调用与预安装阶段。
5. 运行 Rust ELF 依赖闭包审计；missing、unresolved、parse error 或未知搜索语义会阻止归档。
6. 写入 `rootfs.tar.gz`、校验值及构建证据。归档保留原所有者和权限；非root构建对自己新建的不可读文件临时加读权限，随后恢复，输入目录不修改。

生成 `cloudsync-native/` 后，在安装了官方 fnpack 的环境运行：

```bash
fnpack build --nosign -d ../fncs-stage-arm64/cloudsync-native
```

交接版用官方 fnpack 1.3.3 生成未签名包。本版在目标飞牛使用系统里的 fnpack 1.2.4 生成本地验收 FPK。App Center 安装与生产签名仍待独立测试机验收。各项实际结果以 `docs/VALIDATION.md` 为准。staging 成功不表示已经生成可用 FPK。本版保留平台脚本调用形态，九个入口每个只有 shebang 和 exec 转接。生命周期逻辑均在 Rust；同包 hook 避免预安装和旧版升级时调用尚不存在的 Rust 子命令。薄壳生成、参数与退出码可在构建机验证，真实 App Center 的调用和升级流程仍须目标机验收。

## 审计与交付

```bash
cargo xtask audit-tree .
cargo xtask audit-deps . aarch64-unknown-linux-gnu
cargo xtask audit-elf target/aarch64-unknown-linux-gnu/release/cloudsync-native aarch64
cargo xtask vendor-audit ../fncs-stage-arm64/rootfs docs/evidence/dependency-profile.json
cargo xtask source-zip . ../fn-cloud-sync-native-0.2.2-rust.2-source.zip
cargo xtask delivery-zip \
  ../fn-cloud-sync-native-0.2.2-rust.2-source.zip \
  REQUIREMENTS.md HANDOVER.md docs/VALIDATION.md \
  ../fn-cloud-sync-native-0.2.2-rust.2-delivery.zip
```

所有打包输出使用新路径，已有文件不会被覆盖。源码 ZIP 排除 `.git`、构建产物、SDK/原厂包、用户数据库、凭据和状态；必要原厂文件通过固定官方输入准备。内层 SOURCE_MANIFEST 与外层 DELIVERY_MANIFEST/SHA256SUMS 供接手方核验。
