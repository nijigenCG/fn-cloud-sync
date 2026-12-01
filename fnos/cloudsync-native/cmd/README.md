# fnOS 生命周期入口

Rust `xtask` 在打包暂存目录生成九个两行 Bash 转接文件，固定 hook 名并用 `exec -a` 调用同目录的 `cloudsync-hook`。该侧车与 `app/cloudsync-native` 是同一版 Rust 宿主，在暂存目录中为硬链接。

所有 hook 行为由 `src/lifecycle.rs::package_hook` 分派；安装前的无操作回调不依赖应用 target 目录已安装，升级前也不依赖旧版本 C++ 宿主是否认识新的子命令。

这些平台转接文件仍属于 Shell 运行入口。当前原厂 DSM/Cloud Sync 运行时也仍被保留，完整纯 Rust 目标尚未完成。官方打包与目标机验证边界见 `docs/evidence/FNOS_LIFECYCLE.md`、`docs/VALIDATION.md`。

本 README 不进入生成的安装包。
