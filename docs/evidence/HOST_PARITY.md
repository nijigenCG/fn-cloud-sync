# 公开宿主代码差分验证

本验证将原提交 `96d529af900b3635c31fc247c800071205477a34` 的 C++ `common/configure` 函数与 Rust 翻译放在同一组输入、同一个临时文件系统夹具中执行。原函数直接参与运行；参考结果没有由 Rust 实现自行生成。

`tests/fixtures/parity_cases.jsonl` 包含 249 个固定输入。范围包括 URL 编码、表单字段顺序、ASCII 大小写、fnOS 卷和账户别名发现、旧目录映射校验、递归挂载边界、只读选项、规范目录检查、JSON 保存格式和解析边界。`examples/parity_probe.rs` 提供逐行 JSON 输入输出。

## 复现

应用正常构建与测试使用 Rust。下面的外部对照步骤需要 Git 和支持 C++17 的编译器，用于编译固定的原版参考代码。`reference_probe.cpp.txt` 是测试数据；它不参与应用的正常构建。

在源码根目录执行：

```sh
cargo build --locked --examples
cargo run --locked --example parity_reference -- ../port-validation
CLOUDSYNC_REFERENCE_ROOT=../port-validation/reference-source \
  target/debug/examples/parity_compare \
  ../port-validation/configure-cpp-probe \
  target/debug/examples/parity_probe \
  docs/evidence/differential-report.json
```

`parity_reference` 默认下载上游仓库，再通过固定提交导出所需文件。已有完整仓库时，可以传入第二个参数，避免下载：

```sh
cargo run --locked --example parity_reference -- ../port-validation /path/to/original-checkout
```

参考 C++ 文件、可执行文件和编译器信息写入指定的外部目录。`reference-build.json` 记录固定提交、参考源文件和探针的 SHA256。主报告还记录 Rust 文件、输入夹具、参考探针数据和可执行文件的 SHA256。保留报告中的差异可供后续模型逐项复查。

## 比较规则

JSON 结果按照原 json11 数值语义比较，`1` 与 `1.0` 具有相同值。`json_dump` 操作的结果本身是字符串，因此保存内容的空格、排序、转义和数字文本逐字节比较。这个规则在比较开始前确定。

绝大多数用例比较完整结果，包括稳定的业务错误文本。两种底层路径错误和无效 JSON 输入标记为 `outcome`，比较成功/失败状态；成功时仍比较返回值。底层异常文本的区别保存在报告中。参考程序若输出非法 UTF-8，验证器会保存原始十六进制，不会把该用例跳过或算作通过。

## 已知差异与结论范围

原 json11 接受孤立的 `\uD800` 和 `\uDC00`，并生成不合法的 UTF-8 字节。Rust 的 JSON 解析器拒绝这两个输入。两例按失败保留，验证器退出状态为 `1`。缺失目录和把普通文件当作父目录的用例中，两端均拒绝操作，底层异常文本有所不同。

这些结果只覆盖列出的公开宿主函数。它们没有执行 root/chroot 挂载、真实 fnOS 账户初始化、原厂 Cloud Sync 引擎、各服务商登录与传输或浏览器入口。报告不能证明原厂业务全功能等价，也不能证明全部输入逐字节等价。
