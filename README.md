# fn-cloud-sync · 飞牛 fnOS 上的群晖 Cloud Sync

把群晖 Synology Cloud Sync 2.7.3-2721 的原版同步引擎和管理界面移植到飞牛 fnOS ARM64。原版任务向导可以选择飞牛现有目录，并通过网盘官方登录页连接 Google Drive、OneDrive 或百度网盘。

An experimental ARM64 port of Synology Cloud Sync to fnOS, using the original sync engine and web interface with native fnOS folder access.

## 首个公开版本

- 适配对象为 ARM64 飞牛 fnOS 1.2.1102、Cloud Sync ARMv8 2.7.3-2721 和 DSM DS223 7.3.2-86009 用户态组件。
- 使用飞牛统一网关复用指定管理员的登录状态。同步引擎和原版界面在隔离运行环境内启动。
- 启动时发现已挂载数据卷的用户目录、团队目录和应用共享。选择器中 `volN-user-用户名` 对应该用户在存储空间 N 的目录，`data` 对应应用共享 `CloudSyncNative/data`。
- 公开仓库提供适配源码及构建说明。群晖归档、SDK、原厂图标、包含原版组件的 FPK 和测试数据由发布范围排除。请从官方来源取得构建所需文件。

## 构建和安装

1. 按 [构建指南](BUILD.md) 下载、校验并解出官方文件，在 ARM64 飞牛上生成本地 FPK。
2. 在飞牛终端配置本应用的唯一管理员账号。输入现有的飞牛管理员用户名，采用下列命令在私有状态目录保存。这里填写用户名，应用通过飞牛登录态完成认证。

   ```bash
   read -r -p '飞牛管理员用户名: ' fnos_account
   sudo install -d -o root -g root -m 0700 /var/lib/cloudsync-native
   sudo install -o root -g root -m 0600 /dev/null /var/lib/cloudsync-native/owner
   printf '%s\n' "$fnos_account" | sudo tee /var/lib/cloudsync-native/owner >/dev/null
   unset fnos_account
   ```

3. 在飞牛应用中心手动安装生成的 `.tmp/fnos-build/cloudsync-native.fpk`，再启动 Cloud Sync。安装在使用 Btrfs 的数据卷，应用需要挂载目录和创建隔离运行环境所需的系统权限。
4. 用配置好的飞牛管理员登录。点击飞牛桌面的 Cloud Sync 图标，从打开的原版管理桌面进入 **主菜单 → Cloud Sync**。

## 新建同步任务

1. 点击 **新增**，选 Google Drive、OneDrive 或百度网盘，在对应服务商页面完成登录及授权。
2. 在任务向导中选择飞牛本地目录和云端目录。建议首轮使用两个新建的测试文件夹，并确认同步方向、加密和删除传播设置。
3. 在 **摘要** 页确认配置并点 **完成**。到 **任务列表** 和 **日志** 查状态，核对首个测试文件及内容。

## 管理与诊断

| 位置 | 用途 |
| --- | --- |
| 飞牛应用中心 | 启动、停止和查看应用运行状态 |
| `/var/lib/cloudsync-native` | 私有运行文件、管理员配置、任务数据库和诊断日志 |
| `/var/lib/cloudsync-native/startup.log` | 启动错误，包括管理员、卷状态和原版程序初始化 |
| `CloudSyncNative/data` | 应用共享中的本地同步目录 |
| TCP `15132` | 原版管理页与网盘回调，供受信任的局域网访问 |

升级或回退前先停应用，备份私有状态目录和应用共享，再安装对应的自建 FPK。需要保留的任务和凭据位于私有状态目录。挂载记录中的卷或嵌套挂载发生变化时，应用会停止启动以保护原任务。分享日志前请遮盖用户名、地址、令牌、Cookie 和回调参数。

## 验证范围

- 实装环境已验证原版界面、管理员登录接入、本地目录选择、任务预检，以及从飞牛真实目录写入时的 inotify 事件。
- 原版完成向导使用的批量 WebAPI 已通过登录后的只读回归测试。早期隔离实验覆盖了三家官方授权回调，记录了 OneDrive 双向同步与 Google Drive 上传。
- 当前版本的三家日常同步、自动续期、普通账号隔离及 x86_64 仍待分别验证。

本项目是第三方移植实验。群晖、飞牛和各云服务的原版组件及品牌归各自权利人所有。官方输入与构建过程见 [构建指南](BUILD.md)。
