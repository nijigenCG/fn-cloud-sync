# 0.2 原生适配层架构

基线：`b672493563c871761dffe23b3e2842bada78dd25`，上游公开版 0.1.9。

## 代码边界

| 层 | 实现 | 作用与状态 |
| --- | --- | --- |
| fnOS 生命周期入口 | 少量 Bash 包装 | 接收 fnOS 的 start/stop/status，建立 systemd transient service 与独立 mount/PID namespace |
| 宿主适配程序 | C++17，一个 `cloudsync-native` 二进制 | `runtime` 监督服务、迁移状态、展开 rootfs；`configure` 初始化账户/目录；`gateway` 处理 fnOS SSO |
| JSON 解析 | 编译入二进制的 json11 | MIT 源码依赖，没有独立动态库或守护进程 |
| 管理入口 | 小型 C++ CGI + 原厂 standalone 模式 | 保留原厂会话校验；固定 Cloud Sync 应用身份；网页启动参数与配置相互配合 |
| 管理界面 | 原厂 Cloud Sync JavaScript 与 DSM 共享框架 | 原厂单应用分支，保留全部任务向导；独立界面重新实现尚未完成 |
| 同步与云服务 | 原厂 ARM64 引擎、Cloud Sync WebAPI | 继续负责数据库、同步状态机、凭据、云服务接入、加密、过滤与排程 |
| 构建和分析 | Python 3 标准库、Make、系统工具 | 验签解包、输入记录、UI 配置补丁、ELF 审计、可选实验裁剪、打包；不要求 Python 常驻应用 |

## 运行时

`cmd/main` 通过 systemd 管理原生 supervisor。supervisor 只在私有 mount namespace 中运行，保留 PID namespace 和整个控制组的退出清理契约。配置完成后，宿主侧常驻的是同一二进制的 supervisor 与 gateway 两个角色；配置模块在初始化时调用。

原厂侧仍启动 nginx、SCGI、Socket.IO worker、会话/共享/任务相关服务、Redis 和 Cloud Sync。`synonode` 属于保留的原厂 WebSocket 桥；它与实时通知、原厂界面之间的协议尚未被独立实现，当前版本继续保留。

原生 supervisor 消除了原 `runtime-start.sh` 的业务逻辑及 `configure.py`/`sso.py` 的运行时需求。POSIX 挂载、chroot、GNU tar、findmnt、systemd 等现有宿主工具仍被直接 argv 调用，命令参数不经过 shell 拼接。

## 登录链路

飞牛网关连接私有 Unix socket；检查 `SO_PEERCRED` 和指定管理员身份后签发 30 秒单次票据。浏览器在管理端口消费票据，gateway 通过 loopback 请求原厂认证接口并转交 Cookie。成功后直接打开 `/?launchApp=SYNO.SDS.DSCloudSync.Instance`。

构建补丁给原厂应用声明添加 `allowStandalone=true`。原厂 `SYNO.SDS.init` 选择 `initStandaloneDesktop` / `CreateStandaloneDesktop` 并启动 Cloud Sync。Nginx 保持浏览器和 CGI 的 `launchApp` 查询值，CGI 通过 `REWRITE_APP` 提供回退值。原版渲染器和 DSM 共享框架继续提供桌面初始化与会话校验。

票据认证仍需要内部重定向和一次 HTTP 请求。用户不需要手动进入 DSM 主菜单；“零 HTTP 重定向”未被列为已完成。

## 资源边界

gateway 使用固定 4 个 worker、最多 16 个在途连接、最多 64 张票据。请求头、请求体、响应体、子进程输出和 I/O 等待均有上限。启动日志在下一次启动时超过 8 MiB 会轮换，保留一份旧日志。没有添加轮询云服务的新后台任务。

本地编译证明宿主适配程序不链接 DSM SDK；页面 CGI 和共享数据库 initializer 仍链接必要原厂库。实际 NAS 上的 CPU、RSS、安装大小和启动时间需要在同一设备、同一任务集下对照测量，当前没有对应性能承诺。

## 数据与升级

保留 `/var/lib/cloudsync-native` 的路径与 `fnos-storage.json` 格式，保留 `@cloudsync` 数据、原厂账户及现有数据库。旧数据跨卷迁移使用 GNU mv；rootfs 更新保留 etc、usr/syno/etc、CloudSync etc/var/home，并保留 `rootfs.previous`。从中断的 rootfs 切换恢复后会重新校验并安装当前归档。

已有卷 UUID、目录身份或嵌套挂载发生变化时拒绝启动。递归 bind mount 保留只读属性并设置 nosuid/nodev/noexec。目标机必须继续满足原移植版的 Btrfs 应用卷要求。

0.2.1 按当前可见挂载去重，避免覆盖挂载被识别成两个同名卷。初始化会保留 DSM `user.data.conf` 的目录结构和默认文件。

`rootfs.previous` 是运行组件回退材料，完整的数据回退仍需要停机备份私有状态和应用共享。原厂数据库格式没有被替换，也没有执行未经验证的数据迁移。
