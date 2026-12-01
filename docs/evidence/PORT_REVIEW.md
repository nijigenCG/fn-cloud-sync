# Rust 宿主移植审查记录

基线：`96d529af900b3635c31fc247c800071205477a34`。审查日期：2026-12-01。

范围为 `common.rs`、`configure.rs`、`gateway.rs`、`runtime.rs`、`lifecycle.rs`、`process_signals.rs` 和兼容 helper，对照原始 C/C++ 文件及 fnOS `cmd/main`/生命周期脚本。原厂 Cloud Sync 的同步引擎、云服务商、加密格式及数据库算法不属于本轮已完成移植的范围，详见 `ORIGINAL_BUSINESS_AVAILABILITY.md`。

## 已发现的行为差分与修复

### R1：子进程 SIGPIPE 处理发生变化

**级别：P1；已修复，common 的同输入对照已复验。**

原 `main.cpp` 设置 `SIGPIPE=SIG_IGN`。原 `common::run` 和 `runtime::spawn` 使用 fork/exec，子进程继承该忽略状态。Rust `Command` 默认重置 SIGPIPE，初版移植因此改变了子进程在管道关闭后的行为。

对照条件：父进程显式忽略 SIGPIPE，再执行：

```text
argv = ["/bin/sh", "-c", "kill -PIPE $$; printf alive"]
timeout = 2 seconds
```

| 实现 | 退出码 | stdout 字节 |
|---|---:|---|
| 原 C++，从原始源码重新编译 | 0 | `[97, 108, 105, 118, 101]` |
| 初版 Rust | 141 | `[]` |
| 修复后 Rust `run_bytes` | 0 | `[97, 108, 105, 118, 101]` |

修复方法：在父进程读取 SIGPIPE 的 `sigaction`，在 `Command::pre_exec` 中恢复它。runtime 同样保留此行为，并继续按原逻辑重置 SIGTERM/SIGINT。common 与 runtime 均有对应回归测试。

### R2：非 UTF-8 stdout 导致成功命令被判为失败

**级别：P1；已修复，字节输出和 `run_required` 均已复验。**

对照输入：

```text
argv = ["/usr/bin/printf", "\\377"]
```

原 C++ 返回退出码 0、stdout 单字节 `255`。初版 Rust 强制将所有 stdout 转换为 String，返回 `process returned non-UTF-8 text`，连只检查退出码的 `run_required` 也会失败。

修复后增加 `ProcessResultBytes` / `run_bytes`；`run_required` 根据退出码判断。重新编译当前 `common.rs` 的独立探针结果为退出码 0、`[255]`，`run_required=true`。需要文本的调用者显式使用文本包装。

### R3：NSS 用户名被额外限定为 UTF-8

**级别：P2；已按原字节语义修复，真实 fnOS NSS 未实测。**

原 owner 文件读取结果是字节字符串，去除 ASCII 空白后交给 `getpwnam_r`。初版 Rust 先做 UTF-8 解码，提前拒绝部分原始字节。修复后直接去除相同 ASCII 空白、拒绝相同的空值/CR/LF/冒号/NUL，再构造 CString。

已静态确认保留 `getpwnam_r`、`getgrnam_r("Administrators")`、`getgrouplist`、初始 16 个组、最多 65,536 个组、root 文件所有者及 mode 检查。真实 fnOS 本地/域账户查找与组变更撤销需要在目标机验证。

### R4：启动探针的 Unix connect 丢失两秒超时

**级别：P1；已修复调用顺序，受环境限制未复现满 backlog。**

原 `verify_gateway_denies` 在 connect 前设置 `SO_RCVTIMEO` 与 `SO_SNDTIMEO`。初版 Rust 先调用阻塞的 `UnixStream::connect`，连接成功后再设超时。当监听 backlog 满时，连接阶段可能失去原有的超时约束。

修复后使用原始 socket，先设置两个两秒超时，再 connect，随后交给 Rust 的拥有型 socket。当前执行环境拒绝创建 AF_UNIX listener，因此该网络压力场景仍需目标环境测试。静态审查已确认修复顺序与原版一致。

### R5：生命周期命令退出码和输出被改变

**级别：P2；已修复，同一 stub 输入复验一致。**

以临时 PATH 中的 `systemctl` stub 执行 `stop`，stub 对 `show` 返回 `loaded`，对 `stop` 输出两条固定文本并返回 42。没有操作真实 unit，也没有改动 `/var/lib/cloudsync-native`。

| 实现 | 退出码 | stdout | stderr |
|---|---:|---|---|
| 原 fnOS `cmd/main stop` | 42 | `original-stdout\n` | `original-stderr\n` |
| 初版 Rust `lifecycle stop` | 1 | 空 | `Cloud Sync: systemctl failed (exit 42)\n` |
| 修复后 Rust `lifecycle stop` | 42 | `original-stdout\n` | `original-stderr\n` |

原因是原 bash 的 `set -e` 传递具体退出状态并继承 stdio；移植初版经 `run_required` 捕获输出，再统一转为 main 的错误码 1。修复后 `systemd-run` 与 `systemctl stop` 使用无 shell 的继承 stdio 调用，返回具体退出状态；`is-active` 也继承 stdio。这些调用去掉了初版新增的外部等待超时，继续使用原 systemd unit 自身的超时设置。将当前 `common.rs` 与 `lifecycle.rs` 直接编译为临时验收入口后，同一 stub 的退出码、stdout、stderr 与原 bash 完全一致。

### R6：原厂初始化命令仍经过 UTF-8 stdout 限制

**级别：P2；已修复，同一输出夹具四种组合复验一致。**

最终复审发现 `configure::native` 继续经过文本包装，导致原厂命令的非 UTF-8 stdout 被提前拒绝。现已统一改为 `run_bytes` / `ProcessResultBytes`；`synogroup --get` 的成员核验按字节查找原 ASCII 标记 `[cloudsync-admin]`，其它命令继续只使用退出码。

对此实际重新编译原 `configure.cpp`/`common.cpp` 与当前 Rust 模块。专用 `execvp` 夹具只匹配测试路径 `/cloudsync-parity-root` 与 `/probe-command`，将该次虚拟 chroot 调用替换为受控输出 `ff5b636c6f756473796e632d61646d696e5dfe0a` 的进程。正常/失败返回与 required=true/false 的四种组合，原/新输出、退出码和错误文本 **4/4 一致**。本测试没有运行真实 chroot、DSM 命令或账户修改；完整结果为 `native-output-parity.json`，夹具为 `review-fixtures/` 中的参考文本。

### R7：LoadState 捕获改变了输入输出和等待行为

**级别：P2；已修复，原 Bash 与 Rust 进程实际对照通过。**

`$(systemctl show ...)` 原路径只捕获 stdout，继承 stdin/stderr，删除尾部 LF，条件比较不依赖 show 的退出码。原 Rust 路径增加了 30 秒等待、16 MiB 输出上限和 UTF-8 要求，同时丢弃 stderr、关闭 stdin。现已恢复对应的命令捕获行为。

实际执行原 `cmd/main stop` 与当前 Rust `lifecycle stop`，同一个 PATH 内的 systemctl 夹具分别产生非 UTF-8 stdout、读取继承 stdin、产生 17,000,000 字节 stdout。父进程 SIGPIPE 为 DFL 与 IGN 时分别验证，每次最终退出码、stdout、stderr 一致。stop 夹具均返回 42，流程在生产状态清理之前结束，没有操作真实 unit 或生产状态。

最终又从 ARM64 stage3 复制 Rust 打包器实际生成的两行 `cmd/main`，在包含空格的临时目录配上同源码的 **x86_64 release** host，分别直接执行薄壳和用 `/bin/bash` 调用薄壳；没有修改 ARM64 staging 文件。上面三个场景加上 R8 的 SIGPIPE 场景，在 DFL/IGN 两种父状态、Rust 直接入口/生成薄壳直接执行/生成薄壳经 Bash 执行三种路径下，与原 Bash 的 **24/24 项比较一致**。原始输出与源文件/产物哈希见 `lifecycle-output-parity.json`。这验证了生成式、参数分派和 x86_64 进程行为，fnOS App Center 的实机执行仍待验收。

### R8：生命周期及兼容入口的原始 SIGPIPE 状态被覆盖

**级别：P1；已修复，默认与忽略两种父信号状态均已实测。**

原 C++ host 主动忽略 SIGPIPE；原 Bash 生命周期与三个 C/C++ 兼容小程序保留调用方的继承状态。Rust 标准库启动默认处理 SIGPIPE，再加上合并后的 host main 统一忽略，使生命周期的行为发生变化。实际 stop 夹具向自身发送 SIGPIPE：原 Bash 在默认父状态下返回 141、无输出；修复前 Rust 继续执行并返回 42、输出两行文本。

`process_signals.rs` 使用 Linux ELF `.init_array` 在 Rust 标准库初始化之前保存原 `sigaction`。初始化器只调用 libc 并写入静态原子标记。生命周期和兼容小程序进入分派时恢复保存的完整 action；原 host 的 gateway/configure/runtime 保持原主动忽略规则。helper 启动原厂状态程序时通过 `pre_exec` 保留相同继承状态。

修复后，原 Bash 与 Rust 在父 SIGPIPE=DFL 时都返回 141，在父 SIGPIPE=IGN 时都继续执行并返回夹具的 42。另将重新编译的原 C 包状态入口与 Rust **release** helper 的 stdout 接到无读取端的 pipe：DFL 时两者均由信号 13 结束，IGN 时两者均返回 0、stderr 为空，**2/2 一致**，详见 `sigpipe-helper-parity.json`。helper 状态输出调用原 libc `puts`，保留原程序不将忽略 SIGPIPE 时的输出失败转为 Rust panic 的行为。这些验证只使用当前 x86_64 Linux 开发环境，不计作 ARM64 fnOS 安装验收。

### A1：AArch64 `c_char` 签名不匹配

真实 ARM GNU 交叉编译发现 `gateway` 的 inet_ntop 输出缓冲区写成固定 `i8`。AArch64 目标的 `c_char` 类型不同，编译失败。已改为 `[0 as libc::c_char; 46]`，并检查 gateway 中其它同类 FFI 缓冲区。GNU 目标保留系统 libc/NSS 链接，避免通过改用 musl 绕过账户解析差异。

## 已确认保留的流程

以下为逐项源码对照结果；其中需要 root、mount namespace 或 DSM 的部分没有在本轮实际执行。

| 范围 | 对照结果 |
|---|---|
| 网关协议 | 原 `cloudsync-native` 应用路径、15132 管理端口、`fnos-sso#ticket`、消费路径、`SYNO.API.Auth` 原参数、Set-Cookie 返回方式均保留 |
| 网关安全边界 | root peer / nginx UID 1023、当前 owner 复查、Origin 绑定、30 秒单次票据、64 票据、4 worker/16 连接、头和 body 上限、inode 检查、锁文件保留均有对应 Rust 实现 |
| 数据迁移 | 原 `.cloudsync-native` 遗留目录和 `@cloudsync` 迁移规则保留；已有两份数据库时拒绝合并；未知遗留文件阻止静默删除 |
| rootfs 升级 | 检查固定 SHA-256 格式，恢复 `rootfs.previous`，按原顺序 staging/rename，覆盖保留 `etc`、`usr/syno/etc` 及三个 Cloud Sync 持久目录 |
| 原厂启动顺序 | mount、DSM 账户/共享/证书、插件和认证服务、原 WebAPI 服务、nginx、configure、`cloud-sync-starter --start/--status`、网关探针、ready marker、systemd READY 的顺序保留 |
| 停止与错误清理 | 原厂 `--stop` 的 15 秒等待、受监督子进程 SIGTERM、移除 ready/socket、systemd control-group 收尾保持原流程 |
| fnOS 身份和服务 | 保留 `CloudSyncNative` share、`/var/lib/cloudsync-native`、原 unit 名、Type=notify、NotifyAccess=all、私有 mount/PID namespace、240 秒启动及 30 秒停止限制 |

`wait_sockets` 在检测到已退出子进程后将它移出监督集合，避免随后的清理向已回收 PID 发信号。这是失败路径中的显式安全修复；正常启动流程不变。

## 已执行的验证

- 原版 `build/test-gateway`：113 项 unit checks 通过。
- Rust gateway：11 个测试通过，覆盖原始校验向量、并发单次票据、真实 socketpair worker、真实 loopback HTTP、上游失败、cookie、私有文件和连接上限。
- gateway 补充测试实际传递非 UTF-8 User-Agent 与 Set-Cookie，确认字节没有被替换或重新编码。
- 原 Python `GatewayIntegration`：10 项全部被环境的 AF_UNIX listener 限制跳过。**跳过不计为通过。**
- `cargo clippy -p cloudsync-native --lib --tests --features gateway-test-sandbox -- -D warnings` 在 gateway 完成时通过；最终全仓验证由交付验收记录汇总。
- 上述 R1/R2 分别针对原源码重新编译的 C++ 探针和当前 Rust 源码复跑。原 `common.cpp` SHA-256 为 `7c4b3eb0d2cf4cc725a17974d1e8d2f8fef0f15d647bd9f9bf360a5a722bf193`。

## 仍需目标机完成的验收

1. fnOS ARM 实机安装、原任务与数据库保留、重复启动/升级回退、服务停止与清理。
2. 真实 Unix socket 监听、SO_PEERCRED、满 backlog 连接超时、owner 撤销时阻塞上游登录的立即退出。
3. NSS 的本地及目录服务管理员查询、组变更、被撤销账户及非 ASCII 账户输入。
4. 本次仅移植宿主适配代码。原厂云授权、传输、冲突、计划、选择性同步、加密和数据库格式需要独立的原版行为样本与逐方法差分验收。

剩余低层输入边界也应记录：CLI 和部分文本配置调用仍使用 Rust String，任意非 UTF-8 的操作系统路径/文本不是本轮已证明覆盖的输入域；HTTP 状态行、chunk 扩展与 JSON 的异常字节形式也未穷尽对照。本记录不据此声称全输入域或原厂完整业务已经逐项移植完成。
