# C++ 初始化适配层

`cloudsync-native configure ROOT STATE SHARE` 对应原版 `configure.py`。它在应用私有挂载命名空间内，以应用服务的 root 身份运行；命令本身不会创建命名空间。

实现使用 C++17、POSIX、编入程序的 json11。`findmnt`、`mount`、`chroot` 为宿主系统工具，群晖 `synouser`、`synogroup`、`synoshare` 和共享数据库初始化工具在 chroot 内执行。执行采用 argv 数组，不经过 shell。初始化路径不需要 Python 解释器。

## 保留的行为

- owner 必须指向当前 fnOS 管理员，具体检查复用主程序的 owner 校验函数。
- 识别 `/volN` 上 Btrfs/ext4/XFS 文件系统中的 UID 用户目录、`@team` 和 `@appshare`，沿用原共享别名、JSON 字段及实际路径。原来可用的 Cloud Sync 任务继续使用这些路径；同步引擎、任务数据库和加密格式保持原厂实现。
- 对已有 `fnos-storage.json` 的每一项比较路径、文件系统 UUID 及嵌套挂载的 UUID/FSROOT。缺卷、目录消失、替换磁盘、嵌套挂载变化均终止启动。新增加的目录允许加入。
- 轮换内部管理员密码，保留群组和应用权限设置；创建共享数据库前保持原初始化方式，首次有旧数据库时保存备份。
- 为首次创建的应用 `data` 目录设置内部账户 UID/GID，已有目录保持原属主。
- 对源和目标拒绝符号链接及不规范路径，递归绑定目录后设置 `nosuid,nodev,noexec`，保留只读子挂载。发现非预期挂载目标时终止。
- 继续调用 `SYNO.API.Auth`、`SYNO.Core.AppPriv.Rule` 和 `SYNO.Core.QuickStart.Info` 的原版 API，不模拟成功响应。临时初始化会话在成功与失败路径都尝试注销。
- 密码交接文件以 `O_EXCL | O_NOFOLLOW` 和 `0600` 创建。诊断不输出密码、WebAPI 请求、会话标识或工具 argv。

## 本次收紧的检查

存储指纹保存采用同目录原子替换。账户配置完成后，在挂载用户数据前再次发现目录并比较完整指纹，阻止配置期间发生的挂载拓扑变化。绑定过程中还比较源目录的设备号和 inode；变化会让启动失败，原厂同步引擎尚未启动。共享数据库备份权限设为 `0600`。

这些检查沿用并加强原实现的启动保护；用户数据目录仍可能在服务运行后发生变化，长期运行中的文件系统事件和错误处理由保留的 Cloud Sync 引擎负责。

## 验证范围

`tests/test_configure.cpp` 使用临时目录和合成 `findmnt` 数据验证缺卷、换 UUID、丢失/替换嵌套挂载、FSROOT 变化、允许新增目录、用户名回退、符号链接、只读标记，以及 remount 目标范围。测试不调用 mount/chroot，不修改真实账户或同步目录。

共用的进程、状态文件和 HTTP 实现在 `tests/test_common.cpp` 中另行测试：包含进程超时和输出上限、argv 不经 shell、FIFO/符号链接拒绝、原子替换及私有权限、随机票据编码，以及本地 TCP 固定长度/分块响应、歧义报文、截断、超限和读超时。此组测试仅绑定 loopback 随机端口，不连接原厂服务。两组可通过 `make test-cpp` 连同认证策略测试一起运行。

完整 `configure` 命令仍需在 fnOS ARM64 和原厂组件就绪时执行集成验收。未将本地策略测试表述为真实 NAS 安装、同步数据一致性或 WebAPI 兼容测试。
