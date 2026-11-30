# Cloud Sync 单应用入口：原厂代码证据与改造边界

## 已确认的启动方式

DSM DS223 7.3.2-86009 的前端提供真正的单应用初始化分支。入口不需要点击 DSM 主菜单，也不需要用 CSS 隐藏整张桌面。

证据来自本次从官方输入展开的三个文件：

| 文件 | 已确认的行为 |
|---|---|
| `webman/sds/dist/dsm.sds.bundle.js` | `SYNO.SDS.init()` 从浏览器 `location.search` 读取 `launchApp`，并查询该应用的配置 |
| 同上 | 当应用 `type` 支持独立模式，或 `allowStandalone === true`，通过权限校验后调用 `initStandaloneDesktop` |
| 同上 | `initStandaloneDesktop` 使用 `CreateStandaloneDesktop`，设置 `Session.standalone` 和 `standaloneAppName`，直接调用 `AppLaunch` |
| `webman/desktop/dist/dsm.desktop.bundle.js` | 定义 `CreateStandaloneDesktop`，内部创建专门的 Vue 单应用容器 |
| `CloudSync/app/config` | 主应用 ID 为 `SYNO.SDS.DSCloudSync.Instance`，原配置 `type: app`，没有 `allowStandalone` |

原始 `type: app` 配置搭配 `?launchApp=...` 会经过普通桌面初始化后自动启动 Cloud Sync。新增原厂支持的 `allowStandalone: true` 后，同一 URL 选择单应用初始化分支。

`Session.rewriteApp` 还提供另一条单应用分支，但它依赖服务端将 rewrite 配置正确加入 Session。浏览器 URL 中保留 `launchApp` 可以同时给 `get_ui_config`、`get_user_service` 和前端启动选择提供一致的应用 ID。仅改 C++ `WebMan` 内部请求参数无法保证浏览器的 `location.search` 同步改变。

## 本轮补丁

构建接口：

```python
from tools.ui_manifest import patch_cloudsync_standalone
receipt = patch_cloudsync_standalone(cloudsync_app_directory)
```

命令行等价入口：

```sh
python3 tools/ui_manifest.py patch-standalone /absolute/build/CloudSync/app
```

该补丁仅向主应用配置添加 `allowStandalone: true`。`type`、`appWindow`、依赖、权限、云厂商、任务向导和全部其他配置字段保持原值。它校验整个原配置的规范化 JSON SHA256，仅接受已分析的 ARMv8 2.7.3-2721 输入；重复运行时保持幂等。若存在 `config.gz`，补丁先检查内容一致，再同步生成确定性的 gzip。原厂版本或配置发生变化时直接报错，等待重新分析。

SSO 成功页面目标应为：

```text
/?launchApp=SYNO.SDS.DSCloudSync.Instance
```

生产入口仍需保留原厂会话和权限检查。`allowStandalone` 只影响呈现方式，不授予用户权限。单应用启动也不意味着所有 Cloud Sync 功能已在目标机完成验收。

## 动态库与前端的关系

本次同时检查了 x86_64 `libsynohtmlhandler` 的反汇编用于解释页面模板选值：`HtmlHandlerV2Private::CollectTplValues` 在该样本虚拟地址 `0x3be85` 附近将 `launchApp` 传给 `WebMan::In`，默认值取自 `REWRITE_APP`，随后参与 synoman 路径解析。该地址只属于这个 x86_64 样本，不能直接作为 ARM64 文件偏移。

前端分析独立证明了 URL 和应用配置如何选择单应用分支。C++ 入口继续使用原厂会话渲染 ABI，可以保留模板初始化和认证语义；它仍然依赖 DSM 的 UI 库。这里没有把反汇编结果表述成完整恢复了原厂 C++ 源码。

## 依赖清单的真实范围

可生成审计报告：

```sh
python3 tools/ui_manifest.py manifest \
  --dsm-root .tmp/dsm73/rootfs \
  --cloudsync-app .tmp/spk-2721/package/app \
  --output .tmp/ui-dependencies.json
```

工具读取 Cloud Sync 和 DSM modules 的配置，沿显式 `depend` 关系遍历，同时保留每个已选 JavaScript 文件中的共同定义，以免整段文件求值时漏掉相邻类。

对本次原厂输入，扫描登记 1021 个符号，Cloud Sync 的声明与同文件展开共涉及 103 个符号名，直接选中三个 JavaScript 文件：

| 文件 | 未压缩大小 |
|---|---:|
| `CloudSync/app/core.js` | 6,729 字节 |
| `CloudSync/app/dscs_package.js` | 406,653 字节 |
| `webman/modules/FileChooser/FileChooser.js` | 47,384 字节 |

这三个文件共 460,766 字节。该数字不包含 ExtJS、Vue、DSM 公共框架、语言、CSS、图片、页面 bootstrap 或 API 组件，不可用来声称完整 UI 只有这个大小。

原厂 config 存在 15 个未注册的声明依赖名，其中两个仍能在已加载 bundle 的 `Ext.define` 中找到，另外 13 个声明名未在已选脚本定义中找到。运行代码里还存在使用其他名称的向导类与计算式类加载。这进一步说明，仅按 config 字面关系删库或删资源会得到不完整结果。工具如实输出未解引用、同文件定义、重复注册和计算式加载点。

已确认的动态调用还包括：

- Cloud Sync 内若干“打开本地目录”动作调用 `SYNO.SDS.App.FileStation3.Instance`。
- 原厂 FileChooser 的一条路径会启动 `SYNO.SDS.AdminCenter.Application`。
- `core.js` 有六处计算式 `Ext.getClassByName`，类名来自模型、控制器或视图配置。
- DSM 公共框架还会加载帮助、语言、样式、弹窗和其他公共组件。

File Station 和 AdminCenter 调用需要单独验证或改为 fnOS 等价动作；当前包中的存在情况与原版功能一致性不能仅由入口改造推断。

### 当前不能直接删除的部分

`webman/desktop/dist/dsm.desktop.bundle.js` 本身包含单应用容器，因此整个 desktop 目录不能根据名称直接删除。`webman/sds`、`entry`、`synoSDSjslib`、ExtJS、Vue、文本和通用样式仍参与初始化。前端还请求 `SYNO.Core.Desktop.Initdata`、Defs、权限及包状态 API；删除这些服务会影响原厂 UI bootstrap。

本轮的 UI manifest 明确设置 `safe_for_automatic_asset_pruning: false`，不自动删除资源。进一步裁剪需要对任务新建、授权回调、重认证、文件选择、调度、加密、日志、错误弹窗和不同语言逐项记录实际加载。

## 验证

```sh
python3 tests/test_ui_manifest.py
node tests/test_entry.mjs
```

11 个 Python 用例通过，覆盖版本/配置锁定、只添加目标字段、幂等、gzip 一致更新、拒绝陈旧 gzip、拒绝异常配置、依赖遍历以及前端启动分支。

前端回归分两种输入：

1. 仓库内独立编写的简短行为 fixture，用于源码包没有原厂资产时继续验证启动契约。
2. 当本地官方 DSM bundle 存在时，校验 SHA256，直接从该 bundle 提取 `SYNO.SDS.init` 和 `initStandaloneDesktop` 两个函数，将它们放入 Node 隔离上下文，使用模拟框架依赖执行。验证原配置走普通桌面、补丁配置走单应用、URL 缺失、rewrite 分支和权限拒绝。原厂函数不复制进交付源码。

当前环境已运行两种输入的测试。Node 用例证明初始化分支选择和调用顺序；完整浏览器渲染、fnOS 网关、ARM64 原厂动态库执行、真实网盘授权和同步仍须目标设备验收。

### 固定输入指纹

- Cloud Sync 原 `app/config` 文件 SHA256：`848aa8168a1fb5d63ed4414aa25f2636f22e50c955c23df624c162a0b0e290f9`
- Cloud Sync 原配置规范化 JSON SHA256：`998011b51672910035080fc03acf7764635622c442234b749c0e5bd2efe56f54`
- DSM `dsm.sds.bundle.js` SHA256：`cdec9d873c49f01744e1a4aa3ffb2ab4512f0cf71f7c33977a3fc7740cecc7aa`
