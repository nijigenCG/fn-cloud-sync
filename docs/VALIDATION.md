# 本次验证记录

0.2.1 的 ARM64 构建、隔离启停及登录测试记录见 [本阶段进度](PROGRESS.md)。下文为交接附带的 0.2.0 历史记录。

日期：2026-11-30。源码基线：`b672493563c871761dffe23b3e2842bada78dd25`。开发版本：0.2.0。

## 已执行且通过

| 检查 | 结果 | 证明范围 |
| --- | --- | --- |
| Linux x86_64 原生程序构建 | GCC 14.2，C++17，`-Wall -Wextra -Wpedantic -Werror`，成功 | 宿主适配程序源码可编译链接 |
| configure 策略测试 | 30 个检查通过 | 卷丢失/身份变化、嵌套挂载、目录边界、只读继承 |
| common 基础设施测试 | 40 个检查通过 | 有界文件读写、原子文件、argv、进程超时、真实 loopback HTTP 解析 |
| gateway 核心测试 | 113 个检查通过 | 票据、权限策略、Origin、重复头、并发单次消费、容量 |
| gateway worker 集成 | 480 个检查通过 | 真正固定 worker、Unix socketpair 与 loopback mock API，包含实际等待 30 秒过期 |
| Python unittest 统一运行 | 39 个用例，29 通过、10 skip，33.835 秒 | ELF 审计、裁剪、UI 配置补丁及网关集成 |
| ELF 审计测试 | 11 个用例通过，包含在上述 39 项内 | 用 GCC 生成真实 ELF；绝对链接、版本路径、缺依赖、无节头符号恢复等 |
| 实验裁剪测试 | 初次 6 项；补充真实文件名回归后 7 项全部通过 | 新副本隔离、摘要复核、别名保留、拒绝路径越界、字面 `[` 文件名 |
| UI 补丁/入口测试 | 11 个用例通过，包含在上述 39 项内 | 原厂 config 指纹、唯一字段变更、原厂初始化分支的 Node 执行 |
| 真实 DSM SDK C++ 入口 | x86_64 SDK 语法及链接检查通过 | `native-ui-entry.cpp` 和 `native-share-init.cpp`；没有执行 DSM 程序 |
| 源码检查 | Python 编译、Bash 语法、JavaScript 语法、`git diff --check` 通过 | 语法及补丁格式 |
| 官方输入 | Cloud Sync SPK、DSM PAT、QuickConnect SPK 摘要与 SDK 验签通过 | 分析依据与现有版本一致 |
| ARM64 逆向 | 实际 ARM CGI 与 HtmlHandler 指令/动态符号/重定位核对 | 认证存在、OAuth 分发、launchApp 与 REWRITE_APP 默认选择 |

C++ 三组核心测试共 183 个检查。480 个 worker 检查包括一部分重复场景和容量断言，不能解读为 480 项产品功能。Python 用例数与其内部断言不重复当作独立功能统计。

统一运行后，以真实 DSM 全量树执行裁剪预演，发现标准程序 `/usr/bin/[` 的合法文件名被路径规则误拒；修复后单独重跑 7 项裁剪测试通过。实际预演给出 297 个库、359 个同目录链接、113,930,905 字节的实验计划，未创建副本或删除任何原厂文件。该预演仍不证明动态运行兼容。

## 10 个 skip 的原因

当前执行环境的 `socket(AF_UNIX, SOCK_STREAM, ...)` 返回 EPERM，无法建立真实 Unix listener。相应 10 个 listener 测试被明确标记为 skip。环境允许 Unix socketpair 和 TCP loopback，实际 worker/HTTP 协议路径已在这两个接口上执行。

目标 Linux/fnOS 上仍需要跑真实 listener、飞牛网关 UID、nginx UID 1023、socket 权限、管理员撤权后的完整 systemd 控制组退出。测试宏仅编入 `build/test-gateway`；发布程序未启用测试放宽开关。

## 构建产物观察

本次 `-O2 -DNDEBUG` 的 x86_64 宿主程序为 573,232 字节，约 559.8 KiB。`readelf -d` 显示三个直接运行库：`libstdc++.so.6`、`libgcc_s.so.1`、`libc.so.6`。这里仅指新的宿主适配程序；完整应用继续包含原厂同步引擎和 DSM 运行组件。

SDK 链接检查确认原生界面入口新增 JSON 参数赋值后必须显式链接 `-ljson`，生产构建脚本已补齐。详细输入、编译器、源码摘要及链接结果见 `evidence/sdk-build-check.json`。

## 尚未执行

- ARM64 fnOS 编译、fnpack 生成 FPK、真实安装/启动/停止/重启与整组进程回收。
- 实际浏览器中的单应用渲染、飞牛网关认证、Cookie 生命周期和 OAuth 回调。
- Google Drive、OneDrive、百度等真实账户同步、刷新令牌和长时间运行。
- 现有任务数据库升级/回退实测、断电恢复和故障注入。
- 裁剪候选的完整动态装载观测及全功能回归。
- NAS 上的启动时延、空闲 RSS/CPU、传输性能和最终安装体积对照。

保留原厂程序和接口是兼容策略，不能替代以上验收。此交付不应标成“无 DSM 依赖、全功能独立同步引擎已完成”。

## 复现

```bash
make -j2
make test
node tests/test_entry.mjs
python3 -m py_compile lab/build-fnos-app.py lab/synoarchive.py tools/*.py
bash -n fnos/cloudsync-native/cmd/*
```

官方资产不随源码 ZIP 分发。源码包中的普通测试可独立运行；原厂 config/bundle 相关附加测试需要按 BUILD.md 获取并展开官方输入。完整功能的下一步验收见 `FEATURE_MATRIX.md`。
