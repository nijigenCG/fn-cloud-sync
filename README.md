# fn-cloud-sync · 原生适配层重构版

基于 [nijigenCG/fn-cloud-sync](https://github.com/nijigenCG/fn-cloud-sync) 的 `b672493563c871761dffe23b3e2842bada78dd25`，目标为 fnOS ARM64、Cloud Sync ARMv8 2.7.3-2721、DSM DS223 7.3.2-86009。

## 0.2.2-rust.2 实装架构

飞牛应用中心显示版本 `0.2.2`，宿主程序报告 `0.2.2-rust.2`。新版用 Rust 接管飞牛侧的启动、目录映射和登录衔接。群晖 Cloud Sync 2.7.3-2721 继续负责界面、WebAPI、同步、云服务授权与加密，并沿用原任务数据库。

```mermaid
flowchart TB
    B["浏览器 · 飞牛桌面入口"]
    subgraph HOST["飞牛 ARM64 · 宿主与 Rust 适配"]
        H["应用中心 · cmd/cloudsync-hook"]
        R["systemd · Rust 运行监督和目录配置"]
        G["Rust 登录网关 · Unix socket / 单次票据"]
        F["飞牛本地目录 · bind mount"]
        D["私有持久状态 · 原版任务库与配置"]
        H --> R
        R --> G
        R --> F
    end
    subgraph DSM["隔离的 DSM 用户态 · 私有挂载 / PID 命名空间与 chroot"]
        N["Nginx · 管理入口和静态资源"]
        A["原版 Cloud Sync 界面与会话 · SCGI / WebAPI"]
        S["原版同步引擎 · syno-cloud-syncd"]
        X["DSM 支撑服务 · synonode、Redis"]
        N --> A
        A --> S
        X --- A
    end
    C["网盘服务 · Google Drive / OneDrive / 百度云等"]
    B -->|"飞牛会话"| G
    G -->|"兑换原版会话"| A
    B -->|"单应用页面"| N
    R -->|"启动和监督"| S
    F <-->|"本地文件"| S
    D <-->|"任务和连接状态"| S
    A -->|"原版授权流程"| C
    S <-->|"文件同步"| C
```

| 组件 | 实现与依赖 |
| --- | --- |
| Rust 宿主 | `lifecycle` 从受 root 保护的命令入口启动服务。`runtime` 管理 rootfs 和进程。`configure` 发现飞牛目录并配置挂载。`gateway` 校验飞牛身份，使用 30 秒单次票据接入原 DSM 会话。运行依赖 Linux、systemd 和 GNU/glibc。 |
| Rust 兼容入口 | `compat-helper` 对接原厂库的 ABI，包括 `libdsm`、`libsynohtmlhandler` 和 `libsynocore`。 |
| 群晖原版运行层 | 原版前端、SCGI、`SYNO.CloudSync.so`、同步守护进程、Nginx、`synonode` 和 Redis 运行在随应用打包的 DSM 用户态，共用飞牛内核。 |
| 构建工具 | Rust `xtask` 核对原厂输入、应用必要补丁、审计 ELF 依赖并生成安装目录。官方 `fnpack` 负责生成 FPK。 |

飞牛实装已核对版本、启动健康和升级后存量任务保留。界面上的供应商条目反映原版选择器的展示范围，各服务逐项的新授权、令牌续期和传输结果需要单独验收。

### 飞牛实装截图

**任务列表**。裁掉浏览器地址栏，遮盖账号和任务路径。

![飞牛实装 Cloud Sync 原版任务列表](docs/images/cloud-sync-0.2.2-task-list.png)

**网盘供应商选择**。裁取原版新增向导，展示运行中的供应商列表。

![飞牛实装 Cloud Sync 原版网盘供应商选择向导](docs/images/cloud-sync-0.2.2-provider-picker.png)

## 本分支源码基线

**本分支的构建说明对应 0.2.1 源码。** 该版本的 C++17 宿主适配和原版单应用入口曾在 ARM64 飞牛实装。同步引擎、WebAPI、共享界面框架及 DSM 支撑组件均沿用原版。[0.2.1 阶段记录](docs/PROGRESS.md)

## 本次改动

- 原 `sso.py`、`configure.py`、`runtime-start.sh` 的业务逻辑移入一个 C++ 二进制，分别提供 gateway、configure、runtime 三个入口。认证使用固定 worker 池和有界资源。
- 给经过指纹核实的原厂应用配置添加 `allowStandalone=true`，登录后直接指定 Cloud Sync。原厂初始化代码会创建单应用容器，用户不需要再进入 DSM 主菜单。
- 沿用原任务数据库、凭据处理和目录映射。保留卷 UUID、嵌套挂载、只读继承、目录身份和管理员资格检查。
- 使用真实 SPK、PAT 和 SDK 完成 ELF 依赖与符号分析，提取 61 个 WebAPI 方法以及原厂导入方法清单，附局部 ARM64 反汇编复现工具。
- 构建记录输入摘要和依赖报告。缺失必需 ELF 或静态依赖无法解析时停止打包。
- 提供只在新副本中操作的实验依赖裁剪流程，兼容构建保持原厂依赖。候选库尚未经过全功能动态验证。

## 文档导航

| 文档 | 内容 |
| --- | --- |
| [REQUEST_PROMPT](docs/REQUEST_PROMPT.md) | 完整原生重写需求提示词与最终验收目标 |
| [BUILD](BUILD.md) | 本机编译、原厂输入准备、ARM64 FPK 构建 |
| [ARCHITECTURE](docs/ARCHITECTURE.md) | 原生适配层、原厂组件和数据边界 |
| [ENTRY_ANALYSIS](docs/ENTRY_ANALYSIS.md) | 单应用入口的真实代码证据和补丁范围 |
| [ELF_ANALYSIS](docs/ELF_ANALYSIS.md) | 实际动态库、方法、依赖闭包与局部反汇编 |
| [FEATURE_MATRIX](docs/FEATURE_MATRIX.md) | 每项功能的实现方式和验收状态 |
| [GATEWAY](docs/GATEWAY.md) / [CONFIGURE](docs/CONFIGURE.md) | 认证与初始化实现及测试 |
| [PRUNING](docs/PRUNING.md) | 实验裁剪的使用方法和限制 |
| [VALIDATION](docs/VALIDATION.md) | 本次实际执行的检查、通过项和未验证项 |

## 编译原生适配程序

需要 Linux、C++17 编译器和 Make。宿主程序所需 JSON 解析器源码已包含在项目中，可离线编译。

```bash
make -j2
./build/cloudsync-native --version
make test
```

测试还需要 Python 3、Node.js 和系统 C 编译器；其中 Node.js 仅用于验证网页初始化逻辑。测试使用临时目录、socketpair 和 loopback mock，不操作 NAS 真实同步目录或云账号。缺少原厂输入的源码包会明确跳过依赖这些输入的附加测试。

完整 ARM64 FPK 的编译和打包见 [BUILD](BUILD.md)。在目标 ARM64 fnOS 本机编译宿主程序，以匹配本机 glibc/libstdc++；x86_64 开发机编译通过不代表 ARM64 FPK 已安装验收。

## 飞牛安装

沿用唯一指定管理员配置、应用 ID `cloudsync-native`、应用共享 `CloudSyncNative` 和 TCP 15132。原版适配要求应用安装在 Btrfs 数据卷。旧版使用者需要先停服务并保存完整备份，在测试任务上验收这个开发版本。

```bash
read -r -p '飞牛管理员用户名: ' fnos_account
sudo install -d -o root -g root -m 0700 /var/lib/cloudsync-native
sudo install -o root -g root -m 0600 /dev/null /var/lib/cloudsync-native/owner
printf '%s\n' "$fnos_account" | sudo tee /var/lib/cloudsync-native/owner >/dev/null
unset fnos_account
```

用该管理员登录飞牛，从应用中心安装自行构建的 FPK，点击 Cloud Sync 图标。SSO 成功目标为 `http://NAS地址:15132/?launchApp=SYNO.SDS.DSCloudSync.Instance`。私有状态目录和日志仍位于 `/var/lib/cloudsync-native`。

界面保留原版创建向导、任务设置和日志。云服务授权与同步继续使用原版实现。0.2.1 已实装于 fnOS 1.2.1102，原版任务列表和存量任务恢复已通过检查。新建云端授权、文件上传/下载和令牌续期仍待验证。具体边界见 [功能矩阵](docs/FEATURE_MATRIX.md)。

## 依赖分析的数字

已验证来源的 Cloud Sync 包中有 13 个 ARM64 ELF、51 种直接依赖名称；WebAPI 声明含 61 个方法。完整 DSM/Cloud Sync 分析树含 2,430 个 ELF，按记录的原厂入口和动态根得到 270 个静态闭包成员，未解析依赖为 0。

原先整体复制的 `/usr/lib` 顶层 495 个 ELF 中，303 个未被该清单引用，共 114,506,828 字节，约 109.2 MiB。这是待验证裁剪候选，不是已测得的安装空间节省，也不能据此保证所有云服务运行路径完整。

## 源码与原厂输入

源码包包含本项目修改、构建与分析工具、测试、文档和纯数据证据。原厂二进制、DSM SDK、完整原厂脚本/界面、图标、用户数据库与凭据由分发范围排除。官方获取地址和摘要保留在 BUILD.md 与 sources/SHA256SUMS。来源及第三方许可见 [NOTICE](NOTICE.md)。
