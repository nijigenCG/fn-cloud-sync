# 宿主最终复审夹具

这里的 `.txt` 文件是外部行为对照材料，不参与应用或 xtask 构建。原 C/C++ 源码由固定 Git 提交 `96d529af900b3635c31fc247c800071205477a34` 取得；应用源码和库体的完成状态不因存在这些参考夹具而改变。

## 原厂初始化 stdout

`env_chroot_fixture.c.txt` 只拦截测试路径 `/cloudsync-parity-root`、程序 `/probe-command` 的 `execvp("chroot", ...)`。该调用由原版与 Rust 的 `native` 包装经 `/usr/bin/env -i` 发起，拦截后执行受控 `/bin/sh`，输出 `ff5b636c6f756473796e632d61646d696e5dfe0a` 并返回 0 或 42。其余 execvp 调用转交系统原实现。此夹具仅在各自临时测试进程中通过 `LD_PRELOAD` 加载，不是系统设置，也没有操作真实 chroot、账户、共享或原厂程序。

`native_reference.cpp.txt` include 未修改的原 `configure.cpp`，调用其内部 `native` 函数；链接原 `common.cpp` 与 `json11.cpp`。Rust 侧使用当前 `common.rs`、`configure.rs` 的快照，追加同样调用内部函数的测试入口，不改变函数体。分别输入 success/failure、required=true/false，比较退出码和完整 stdout/stderr。结果为 `../native-output-parity.json`。

复现时可先用 `cargo run --example parity_reference -- WORK_DIR LOCAL_UPSTREAM_REPO` 取得固定原源码，再将上述文本复制成临时 C/C++ 源、编译夹具与参考入口。Rust 入口调用形态为：

```rust
native(
    Path::new("/cloudsync-parity-root"),
    &["/probe-command".into(), case.into()],
    required,
)
```

仅该临时子进程设置 `LD_PRELOAD` 为夹具共享库；不要修改安装目录或生产服务的环境。输出使用十六进制以保留非 UTF-8 字节。

## 生命周期与 SIGPIPE

`systemctl.txt` 是放入临时 PATH 的可执行夹具。show 的 binary/stdin/large 场景分别测试字节保留、stdin/stderr 继承、17,000,000 字节捕获。stop 总是失败，确保原脚本和新实现均在生产 ready/socket 清理之前结束；pipe 场景先向自身发送 SIGPIPE。

把固定提交的原 `cmd/main` 与本版 release host 分别运行，设置 `TRIM_DATA_SHARE_PATHS=/vol1/@appshare/CloudSyncNative`、`TRIM_APPDEST` 为临时目录，stdin 为 `from-in`，捕获最终退出码/stdout/stderr。创建子进程前明确设置父 SIGPIPE 为 DFL 或 IGN。再复制本版 `package-stage` 实际生成的两行 `cmd/main` 到带空格的临时路径，配同架构 release host 为 `cloudsync-hook`，覆盖直接执行薄壳与 `/bin/bash` 调用两种方式。结果为 `../lifecycle-output-parity.json`，记录了生成脚本与实际 x86_64 release ELF 的哈希。

另将原 `lab/native-package-status.c` 编译为参考程序，对原版和 Rust helper 运行 `show -p Job syno-packages.target`。stdout 接到读端已关闭的 pipe，分别继承 DFL/IGN，比较信号终止或退出状态与 stderr。结果为 `../sigpipe-helper-parity.json`。正常 Cargo 测试中的 `tests/process_entry.rs` 也保留了相关回归检查。

这些夹具验证宿主行为，不能作为 ARM64 NAS 安装、真实 DSM 调用或真实云账号的验收证据。
