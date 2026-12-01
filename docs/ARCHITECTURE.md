# 当前架构与语言迁移边界

当前入口、数据和业务流与固定 0.2.1 保持对应。`cloudsync-native` Rust 程序提供 gateway、configure、runtime 和 lifecycle；`cloudsync-compat-helper` 负责三个原 C/C++ 小入口的同等调用。

fnOS 图标到 Rust gateway，使用原宿主 NSS 管理员判定，发出 30 秒单次票据。原 SSO 前端消费票据后，通过原 `SYNO.API.Auth` 获得 DSM Cookie，再进入原 Cloud Sync 单应用界面。管理页的 61 项 Cloud Sync WebAPI、原目录/API 辅助方法与 Socket.IO 仍交给原厂服务。服务商发现及全部同步仍由原厂组件执行。

## Rust 宿主

- `process_signals.rs` 在 ELF 初始化阶段记录进入 Rust runtime 前的 SIGPIPE，生命周期与兼容入口恢复原继承状态，原 C++ host 入口保持原有忽略状态。
- `common.rs` 保留文件读写模式、NSS、命令 argv、信号继承、超时和原 HTTP framing；原始字节 API 支持 Cookie/User-Agent 和命令 stdout。
- `gateway.rs` 保留 root peer/原 nginx 身份、4 worker、16 连接、64 票据、30 秒期限、Origin/IP 绑定、单次消费和撤权时点。
- `configure.rs` 保留 `fnos-storage.json`、卷与子挂载身份、递归 bind/只读继承、账户与原 API 请求顺序。JSON 持久化保持 json11 的空格、键排序与转义形式。
- `runtime.rs` 保留旧 rootfs 升级与持久目录、原服务启动顺序、原引擎启停、ready/notify 及错误清理。
- `lifecycle.rs` 接管原 cmd 脚本中的业务逻辑；九个两行 Bash 转接通过固定 `argv[0]` 执行同包 `cmd/cloudsync-hook` Rust ELF。该 ELF 与 app 内宿主相同，因此预安装和从旧版升级的初始化阶段也能执行。应用标识和 systemd 属性不变。

## 原 ABI 入口

`cloudsync-compat-helper` 的 `systemctl` 分派保留原包状态查询。共享数据库初始化继续调用 `SLIBCBdbOpen/Close`；单应用页面继续调用原 `WebMan` 与 `HtmlHandlerV2`。这两类调用依赖原 DSM 库。

库文件 SHA256、目标 GNU/glibc、对象大小/对齐和导出符号固定。C++ 方法使用 `C-unwind` ABI；对象正常析构顺序保留。库映射保持到短进程退出，避免异常展开时卸载类型信息。真实 DSM loader 与页面渲染仍需目标机验收，不能依据 sizeof 或正常编译断言可用。

## 构建

Rust xtask 验证归档哈希，通过原 SDK 验签 API 准备输入，在新目录中展开原始选择的 DSM 文件与整个 Cloud Sync 包，应用原版已有 UI 补丁，写入 Rust host/helper。打包必须通过原服务商数组、61 方法、逐文件业务资产和完整 ELF 闭包检查。缺失必要库则停止；无静态自动裁剪。

源码审计与完整运行时审计是两个范围。源码正常构建已统一为 Rust；完整运行时仍含九个薄 Bash 入口及原厂 ELF、Node、Redis、nginx 与 DSM 库，最终纯 Rust 门槛未通过。
