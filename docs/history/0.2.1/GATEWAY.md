# 原生 SSO 网关

`src/gateway.cpp` 将原 Python SSO 常驻服务移植为 C++17。运行时使用标准库、POSIX 和编译进二进制的 json11；不需要 Python HTTP 服务器或独立 C++ Web 框架。

```sh
cloudsync-native gateway /absolute/path/fnos-sso.sock /absolute/path/password /var/lib/cloudsync-native/owner
```

三个路径分别为 fnOS 网关 UNIX socket、启动时生成的临时内部密码、指定 fnOS 管理员文件。生产模式必须以 root 运行。内部请求固定发往 `127.0.0.1:15132`，不会根据浏览器 Host 修改连接目的地。

## 兼容协议

1. fnOS 网关 GET `/app/cloudsync-native/` 或 `/`。
2. 服务校验 UNIX peer UID、fnOS 注入的用户 ID 和管理员标志，以及当前账户管理员资格。
3. 返回一次性票据，303 到 `http://<经过校验的主机>:15132/fnos-sso#<ticket>`。
4. 管理端 nginx 代理 POST `/fnos-sso/consume`，发送 43 字节票据、Origin 和客户端 IP。
5. 网关调用原厂 `SYNO.API.Auth` v6 login，内部账号 `cloudsync-admin`、session `DSM`、cookie 格式。
6. 成功后返回 204 及原厂 Set-Cookie；后续页面目标由 SSO 页面决定。

此协议保留现有客户端 IP 会话绑定和原厂认证语义。网关本身仍使用原有票据跳转；应用入口的页面改造和同步引擎原生化属于其他模块。

## 身份与文件边界

- 网关入口要求 `SO_PEERCRED` 的 UID 为 0；票据消费要求 UID 为 1023，与原运行环境 nginx worker 一致。
- 只有指定 owner 的 `X-Trim-Userid` 和 `X-Trim-Isadmin: true` 可以取得票据。浏览器自行填写这些头不能改变内核报告的 peer UID。
- owner 校验使用共享 `owner_uid()`：安全打开普通文件、root 所有、无 group/other 权限，并检查宿主机 `Administrators` 组。每个请求重新检查，主循环每两秒复核。
- 主循环发现管理员资格失效时立即退出，包括正在等待原厂 login 响应的情况。退出关闭所有进程文件描述符；运行服务的 `KillMode=control-group` 清理其余进程。该退出路径不等待固定 worker join，避免 12 秒上游等待延迟撤权。
- 临时密码使用 `openat(O_NOFOLLOW|O_NONBLOCK|O_CLOEXEC)`，校验普通文件、所有者、私有权限、单一硬链接、最大 4096 字节。父目录必须由预期用户持有且不可由 group/other 写入。删除前复核 inode；目录边界防止非可信用户在检查与 unlink 之间替换文件。
- socket 目录必须由预期用户持有且不可由 group/other 写入。socket 设置 root:1023、0660。
- `<socket>.lock` 使用 `flock` 防止重复启动覆盖正在运行的 socket。锁文件有意保留，避免删除后出现两组进程锁住不同 inode。
- 拒绝把普通文件、符号链接或不属于预期用户的对象当作旧 socket 删除。退出仅清理本进程创建的 socket inode。
- 错误消息使用固定操作描述，不记录密码、Cookie、票据、HTTP 请求参数或云服务凭据。

## 有界资源

| 项目 | 生产上限 |
|---|---:|
| 请求 worker | 固定 4 个 |
| 活跃和排队连接合计 | 16 个 |
| 每批 accept | 32 个 |
| HTTP 头总长度 | 8192 字节 |
| HTTP 头数量 | 48 个 |
| 请求体 | 43 字节 |
| 请求读取时间 | 从 accept 起累计 15 秒，包括排队时间 |
| 响应写入时间 | 2 秒 |
| 原厂 login 时间 | 12 秒 |
| 尚未消费的票据 | 64 个 |
| 票据有效期 | 30 秒，单次使用 |
| 原厂 cookie 总量 | 16 个、总计 16 KiB |

满负荷的 listener 对后续连接尽力发送 503 并关闭。请求采用绝对读取截止时间，持续发送少量数据不会无限延长连接寿命。支持单请求连接，关闭 keep-alive；拒绝 Transfer-Encoding、重复身份/Origin/Host/Content-Length 头、obs-fold 和歧义请求长度。

错误 Origin 不会烧掉一个有效票据；成功匹配 Origin 后立即删除票据，再执行原厂 login。原厂登录失败后必须重新取得票据，旧票据不能重试。

## 测试与当前验证范围

```sh
make build/test-gateway
./build/test-gateway
python3 tests/test_gateway_integration.py ./build/test-gateway
```

测试二进制单独定义 `CLOUDSYNC_GATEWAY_TEST`。该宏未出现在生产编译目标中。测试模式要求显式 `--test-sandbox PORT` 参数且当前用户为非 root，owner 文件使用本机 UID 测试格式，允许模拟原厂 login 的 TCP loopback 端口；生产程序不存在这些参数和放宽规则。

核心测试直接执行协议和票据代码，覆盖：重复/大小写混淆请求头、过期边界、错误 Origin、单次消费及并发重放、票据数量上限、Host/IPv6/IP 校验、错误 peer 身份和超大 body。

worker 集成测试通过 Linux `socketpair(AF_UNIX)` 连接真实的固定 worker，并对真实 TCP loopback mock 原厂服务发送 HTTP。覆盖成功取得 cookie、重放拒绝、错误 Origin、权限变化期间禁止返回 cookie、原厂登录失败、16 个慢连接和绝对超时、队列上限、恢复服务、真实等待 30 秒的票据过期、密码符号链接/权限/消费规则。测试读取真实 `SO_PEERCRED`；错误 UID 分支通过显式传入错误身份验证，未模拟另一个操作系统账户。

完整 listener 集成测试另行覆盖实际 UNIX bind/accept、socket 权限、进程级撤权退出、重复进程锁和密码文件启动校验。若运行环境禁止创建 AF_UNIX listener，测试会明确 skip 这组用例，并继续运行 socketpair worker 集成；不会将 skip 计作通过。

当前开发环境允许 socketpair 和 TCP loopback，禁止 `socket(AF_UNIX, SOCK_STREAM, ...)`（EPERM）。因此实际 fnOS 网关连接、UID 1023 nginx 对接、管理员组变更、原厂认证响应和 systemd 整组退出仍须在目标 fnOS ARM64 上验收。mock 通过不构成目标环境功能等价或性能数据。
