# 原实现到 Rust 的对应表

基线提交：`96d529af900b3635c31fc247c800071205477a34`。本表记录当前可定位的迁移对应关系和仍在原厂执行的边界，不能作为全输入域等价证明。

## 公开宿主函数

| 原实现 | 当前 Rust 位置/函数 | 对应语义 |
| --- | --- | --- |
| common::read_file / write_atomic | common::read_bytes/read_file、write_atomic_bytes/write_atomic | 受限文件读取、权限、临时写入与原子替换 |
| common::random_token | common::random_token | getrandom 与原 URL-safe base64 票据形式 |
| common::owner_uid | common::owner_uid | root 私有 owner、NSS 用户与管理员组解析 |
| common::parse_json / lower_ascii / url_encode / form_encode | common 同名函数；configure::json_dump | 原 JSON 及文本协议边界，已知 surrogate 差异单列 |
| common::run / run_required | common::run_bytes/run/run_required | argv、进程组、输出上限、超时和信号继承 |
| common::HttpResponse::all / http_request / Reader | common::HttpResponseBytes、HttpResponse、http_request_bytes/http_request、Reader | 原 HTTP framing、header/cookie 字节与超时 |
| configure::mounts / command_json / mount_table / host_accounts | configure 同名函数 | findmnt JSON 与原 fnOS 目录/账户关系 |
| configure::native / register_share / mount_share | configure 同名函数 | 原 chroot 命令、共享注册、bind mount 与只读规则 |
| configure::split / internal_account / identity_number | configure 同名函数 | 原 passwd 字段、UID/GID 初始化语义 |
| configure::request / write_password | configure 同名函数、parse_api_response、retry_login | 原 DSM API、transport 重试与私有凭据交接 |
| configure::discover_shares / validate_previous_shares | configure 同名函数 | UUID、FSROOT、目录身份和旧映射校验 |
| configure::require_safe_directory / remount_options / validate_submounts | configure 同名函数 | 路径组件、只读 token、嵌套挂载边界 |
| configure::configure_main | configure::configure_main | 原调用顺序与旧存储映射 |
| gateway::parse_headers / read_request | gateway 同名函数 | 原方法/路径/header/body/管线限制 |
| gateway::management_origin / canonical_ip / trusted_gateway | gateway 同名函数 | Origin、IPv4/IPv6、peer 与 owner 判定 |
| gateway::Tickets / private_file | gateway 票据结构、private_file | 单次消费、期限/容量、inode/mode 边界 |
| gateway::respond / Workers | gateway::respond、Runtime/worker 结构 | 四 worker、十六连接、错误响应、上游 Cookie |
| gateway::gateway_main / 信号与 socket 清理 | gateway::gateway_main、SocketIdentity/SignalGuard | 监听身份、锁、撤权和仅清理自有 socket |
| runtime::directory/touch/install_file/link_to | runtime 同名函数 | 原目录、字节文件、权限与链接 |
| runtime::dsm_argv/spawn/dsm/wait_sockets | runtime 同名函数与 wait_launcher | 原服务启动参数、信号、launcher 与监督 |
| runtime::private_state/migrate_legacy/install_rootfs | runtime 同名函数 | 原持久目录、数据库冲突保护和 rootfs 升级 |
| runtime::redirect_log/notify_ready/verify_gateway_denies | runtime 同名函数与 probe_gateway | 日志、systemd 通知与无身份探针 |
| runtime::runtime_main | runtime::runtime_main | 原厂整套服务、引擎与网关的监督顺序 |
| 原进程启动与信号继承 | process_signals::restore_entry_sigpipe、各 Command::pre_exec | Rust runtime 初始化前记录；宿主、生命周期和小入口按原策略分流 |
| main.cpp main | main.rs dispatch/main | 原 gateway/configure/runtime CLI；新增内部 lifecycle 与诊断入口 |
| fnOS cmd/main 与八个 callback/init | lifecycle::lifecycle_main/package_hook | 原启停与安装钩子业务；九个薄 Bash 转接由 xtask 生成 |

0.2.2-rust.2 根据实机 ACL 结果，从 root 保护的命令 hook 启动 supervisor。网关通过 `/proc/self/exe` 执行同一 inode。应用 ID、状态路径和原厂启动顺序保持。

生命周期中的 `systemctl show` 是原 Bash 命令替换语义，不能套用 common::run 的额外时限、stdout 上限或 UTF-8 要求。所有必要命令保持 argv 执行；无需把原生命周期业务重新写回 Shell。

## 三个小入口

| 原入口 | Rust | 仍依赖的原业务 |
| --- | --- | --- |
| lab/native-package-status.c | compat-helper::package_status | 原 cloud-sync-starter 状态和原卷条件 |
| lab/native-share-init.cpp | compat-helper::share_init | libsynocore 的 Berkeley DB 共享数据库 API |
| lab/native-ui-entry.cpp | compat-helper::ui_entry | libdsm WebMan、libsynohtmlhandler HtmlHandlerV2 |

这三个可执行入口的项目源码已改为 Rust。库内实现仍未翻译，ABI、异常和所有者生命周期证据位于 evidence。

## 构建与审计

| 原文件 | Rust 对应 | 边界 |
| --- | --- | --- |
| lab/build-fnos-app.py | xtask/src/stage.rs、ui.rs | 原完整文件选择、原 UI 补丁、归档所有者/权限、薄平台入口 |
| lab/synoarchive.py | xtask/src/sdk.rs | 原 SDK 签名/提取 API 的调用；签名算法仍在原库 |
| tools/elf_audit.py | xtask/src/vendor_audit.rs + ELF 解析 | 实际库闭包、虚拟 rootfs 链接和 RPATH/RUNPATH |
| tools/ui_manifest.py | xtask/src/ui.rs | standalone 的精确修改与指纹校验 |
| tools/prune_runtime.py | 当前仅提供审计证据 | 没有启用自动裁库；库体仍原厂时不能用静态未达节点决定删除 |
| tools/source_bundle.py | xtask source-zip/delivery-zip | 排除运行数据、双层清单、逐文件摘要、拒绝覆盖已有输出 |
| tools/disassemble_elf.py | 实际 Ghidra 局部分析资料 | Ghidra 为外部分析工具；六段伪 C 为参考资料，不参与正常构建 |

## 原厂业务层

`docs/evidence/rust-translation-status.json` 按原 61 个 API 列出状态。所有这些方法仍由原 `SYNO.CloudSync.so` 执行，当前没有任何一项被包装成“已完成 Rust 服务商实现”。原同步 daemon、starter、存量数据库、加密与必要 DSM 库也保留。

GetAvailableClouds、百度分片、Google 上传/下载、OneDrive 默认盘和下载这六段已经实际局部反编译，尚未切换生产路径。GetAvailableClouds 已生成首批七个原厂 HTTP 行为样本，见 [ARM64 对照](evidence/available-clouds-arm64.json)。进一步翻译需要其依赖类型、调用方、回调、错误表、凭据刷新与同步状态机的证据。仅列举导出符号或提供六段代码不构成完整服务商协议恢复。
