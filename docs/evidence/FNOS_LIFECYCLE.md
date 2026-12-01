# fnOS 生命周期入口保真

版本：`0.2.2-rust.1`；核对日期：2026-12-01。

## 已确认的官方契约

飞牛官方[应用框架](https://developer.fnnas.com/docs/core-concepts/framework/)将 `cmd/main` 和八个安装、升级、卸载、配置回调定义为生命周期脚本，示例使用 `#!/bin/bash`。官方说明 `install_init` 在应用文件安装前运行。官方公开文档没有承诺直接把 `cmd/main` 换成 ELF 后仍能运行。

本轮还核对了官方 [llms-full.txt](https://developer.fnnas.com/llms-full.txt)，其中公布了 fnpack 1.3.3 的 Linux amd64 下载地址及本地打包方式。工具取自该固定官方地址，未采用第三方分发副本。

## 本版入口形式

Rust 打包器 `xtask/src/stage.rs::install_lifecycle_hooks` 生成九个两行 Bash 转接文件。每个文件的 hook 名来自固定白名单，例如：

```bash
#!/bin/bash
exec -a main "$(dirname -- "${BASH_SOURCE[0]}")/cloudsync-hook" "$@"
```

`cmd/cloudsync-hook` 是本版 Rust host，与 `app/cloudsync-native` 具有相同 SHA256。暂存目录中二者为硬链接。程序通过 `argv[0]` 分派至 `src/lifecycle.rs::package_hook`。

此安排保留了以下行为：

- 安装前回调可使用与自身同目录的 Rust 侧车，六个原无操作回调继续立即返回 0，不依赖 `TRIM_APPDEST` 已存在。
- 升级前回调调用本包 Rust 代码，避免将新的 `lifecycle` 子命令交给旧版本 C++ 宿主。
- `main start/stop/status` 使用原应用标识、共享目录、状态目录和 systemd unit；升级前及卸载前执行原停止流程。
- `exec` 传递参数及最终退出码，不增加持续驻留的 Shell 进程。实际生命周期业务代码在 Rust 中。

**运行包仍包含这九个 Shell 平台转接文件，以及尚未翻译的原厂运行时。最终“除必要前端之外全 Rust”的目标尚未完成。** 源码树审计没有发现非 Rust 业务源文件，不能据此推导运行包没有 Shell、Node 或 DSM 组件。

## 已执行与待执行的检查

`generated_platform_hooks_preserve_arguments_and_exit_status` 使用真实 Bash 执行生成的转接文件，覆盖含空格的目录、只有文件名的 `BASH_SOURCE`、字面引号与 `$` 参数、`exec -a` 名称、退出码 42，以及 Rust 侧车与 host 的硬链接关系。其 `/bin/sh` 侧车是参数观察器，不能据此声明 DSM 或 fnOS 已运行。

官方 fnpack 的实际打包及内外归档检查结果独立记录在 `fnpack-validation.json`。fnpack 1.3.3 的 `--nosign` 选项用于本地调试，本轮不会读取签名私钥，也不会将未签名包描述为生产发布包。

尚需 fnOS ARM64 测试设备验证：原安装入口、旧版升级前调用顺序、应用中心 start/stop/status、真实 Unix socket、NSS、rootfs 挂载以及原云账号流程。官方打包器通过与本地 Bash 回归不能代替这些目标机验收。

本次官方 fnpack 归档头保留了构建用户的 UID/GID 1000。原 rootfs 内的厂商所有者由 Rust staging 按原记录写回；这与外层应用包的归属是两件事。fnOS 安装器对 `run-as: root` 的目录和文件归属处理尚未实测，需核对安装后 `target`、`cmd` 及宿主文件的实际属主和可写权限。原生命周期的 `TRIM_APPDEST` 属主检查保持生效。
