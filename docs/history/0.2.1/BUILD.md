# 构建 fn-cloud-sync 0.2 原生适配开发版

## 原生程序与开发测试

在 Linux 上编译宿主适配程序，只需要 C++17 编译器与 GNU Make：

```bash
make -j2
./build/cloudsync-native --version
make test
```

`make test` 还使用 Python 3、Node.js、系统 C 编译器和本地 loopback。测试不会接触真实 NAS 数据；测试专用网关仅在独立测试目标中编译。某些执行环境禁止 Unix listener，相关用例会明确 skip。缺少官方解包输入时，原厂 UI 样本测试会 skip，普通源码测试仍可运行。完整验证范围见 `docs/VALIDATION.md`。

部署目标为 ARM64 fnOS。应在该目标机上编译宿主程序以匹配宿主系统库。`lab/native-ui-entry.cpp` 和 `native-share-init.cpp` 使用下文的 DSM SDK 头文件和库，渲染入口直接链接 `-lsynohtmlhandler -ldsm`。ARM64 FPK 应在 ARM64 目标上构建和验收。

## 从官方归档构建 FPK

在 ARM64 飞牛 fnOS 上执行。需要 Python 3.11 或更高版本、C/C++ 编译器、GNU tar、xz、curl 和 [飞牛官方打包工具 fnpack](https://developer.fnnas.com/docs/)。本项目验证过 fnpack 1.2.4。构建在临时目录展开 DSM SDK 和运行文件，请准备足够空间。下面的相对路径均从仓库根目录开始。

## 下载并校验

| 输入 | 官方文件 |
| --- | --- |
| Cloud Sync ARMv8 2.7.3-2721 | [CloudSync-armv8-2.7.3-2721.spk](https://global.synologydownload.com/download/Package/spk/CloudSync/2.7.3-2721/CloudSync-armv8-2.7.3-2721.spk) |
| DSM 7.3.2-86009 DS223 | [DSM_DS223_86009.pat](https://global.synologydownload.com/download/DSM/release/7.3.2/86009/DSM_DS223_86009.pat) |
| DSM 7.3 RTD1619B SDK | [开发库 dev.txz](https://global.synologydownload.com/download/ToolChain/toolkit/7.3/rtd1619b/ds.rtd1619b-7.3.dev.txz)、[头文件环境 env.txz](https://global.synologydownload.com/download/ToolChain/toolkit/7.3/rtd1619b/ds.rtd1619b-7.3.env.txz) |

保留原文件名并放在 `.tmp/downloads/`。对照仓库校验表检查全部文件。

```bash
(cd .tmp/downloads && sha256sum --check ../../sources/SHA256SUMS)
```

## 准备构建输入

在干净的构建目录中执行以下命令。SDK 和签名归档内容均解到 `.tmp/`。解包工具使用原版 SDK 验证签名并复核输入哈希。

```bash
set -euo pipefail
inputs="$(pwd -P)/.tmp"
downloads="$inputs/downloads"
mkdir -p "$inputs"/{toolkit73/dev,sdk-ui-headers,dsm73/pat,spk-2721/meta,fnos-vendor-relay/spk}

tar -xJf "$downloads/ds.rtd1619b-7.3.dev.txz" -C "$inputs/toolkit73/dev"
tar -xJf "$downloads/ds.rtd1619b-7.3.env.txz" -C "$inputs/sdk-ui-headers"

sdk_lib="$inputs/toolkit73/dev/usr/local/aarch64-unknown-linux-gnu/aarch64-unknown-linux-gnu/sysroot/usr/lib"
sha_from_table() { awk -v name="$1" '$2 == name { print $1 }' sources/SHA256SUMS; }

spk=CloudSync-armv8-2.7.3-2721.spk
env LD_LIBRARY_PATH="$sdk_lib" python3 lab/synoarchive.py \
  "$downloads/$spk" "$inputs/spk-2721/meta" --kind spk --sha256 "$(sha_from_table "$spk")" \
  --member INFO --member package.tgz --member scripts/start-stop-status

pat=DSM_DS223_86009.pat
relay=packages/QuickConnect-armv8-1.0.9-0171.spk
env LD_LIBRARY_PATH="$sdk_lib" python3 lab/synoarchive.py \
  "$downloads/$pat" "$inputs/dsm73/pat" --kind pat --sha256 "$(sha_from_table "$pat")" \
  --member hda1.tgz --member "$relay"

env LD_LIBRARY_PATH="$sdk_lib" python3 lab/synoarchive.py \
  "$inputs/dsm73/pat/$relay" "$inputs/fnos-vendor-relay/spk" --kind spk \
  --sha256 c1a5055bbef210662a1488b7a72842149f6782915a7cca1ea362c9d8356ebce1 \
  --member package.tgz
```

## 打包

```bash
sudo python3 lab/build-fnos-app.py --fnpack /usr/local/bin/fnpack
```

构建器先用 Make 编译新的 C++ 宿主适配程序，再从已验证的归档提取原厂运行文件，编译三个小型兼容入口。它对原厂配置应用单应用入口补丁，生成 ELF/UI 依赖报告并验证必需 ELF 闭包，最后调用 fnpack 生成 `.tmp/fnos-build/cloudsync-native.fpk`。如果 fnpack 已在构建进程的 PATH 中，可省略 `--fnpack`。构建输入和输出可分别用 `--inputs` 与 `--output` 指定，输出目录必须尚未创建。

可用 `--native-binary /absolute/path/cloudsync-native` 指定预编译的 ARM64 宿主程序；构建器检查 ELF 架构，不接受 x86_64 文件。不要传入启用了测试宏的产物。

默认构建保留兼容依赖。明确需要测试静态裁剪候选时，使用独立输出目录：

```bash
sudo python3 lab/build-fnos-app.py \
  --fnpack /usr/local/bin/fnpack \
  --output .tmp/fnos-build-experimental \
  --experimental-prune
```

该选项只在新建副本里删除报告允许的 `/usr/lib` 顶层候选库，并记录每个删除项。它不证明动态加载、服务商插件和全功能兼容；目标机回归前保留兼容构建。详见 `docs/PRUNING.md`。

构建输出还包含 `build-inputs.json`、`dependency-report.json`、`ui-dependencies.json`、`standalone-entry.json`、`pruning-report.json`。完整输入摘要是复现记录，官方原始归档校验与验签仍按上面的步骤执行。

生成的 FPK 含原版运行组件，供本地安装使用。安装、账号设置和同步步骤见 [README](README.md)。
