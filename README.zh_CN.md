# Qubit IO Binary

[![Rust CI](https://github.com/qubit-ltd/rs-io-binary/actions/workflows/ci.yml/badge.svg)](https://github.com/qubit-ltd/rs-io-binary/actions/workflows/ci.yml)
[![Coverage](https://img.shields.io/endpoint?url=https://qubit-ltd.github.io/rs-io-binary/coverage-badge.json)](https://qubit-ltd.github.io/rs-io-binary/coverage/)
[![Crates.io](https://img.shields.io/crates/v/qubit-io-binary.svg?color=blue)](https://crates.io/crates/qubit-io-binary)
[![Rust](https://img.shields.io/badge/rust-1.100.1+-blue.svg?logo=rust)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)
[![English Document](https://img.shields.io/badge/Document-English-blue.svg)](README.md)

`qubit-io-binary` 让 Rust 应用在既有流上读写结构化二进制协议，而不把协议绑定到
某种文件类型或异步运行时。它把 `qubit-codec-binary` 的缓冲区 codec 适配到
`qubit-io` 流抽象：

- 同步扩展基于 `ByteInput` 与 `ByteOutput`；
- 异步扩展基于 `AsyncInput<Item = u8>` 与 `AsyncOutput<Item = u8>`；
- 两套 API 共享 fixed-width、LEB128、ZigZag 和 UTF-8 codec 语义；
- 同步 typed reader/writer 可携带字节序或解码策略；
- 同步 buffered wrapper 用于摊薄大量小读写的开销。

核心 API 不依赖 Tokio、`futures-io` 或某个 executor。生态异步流通过
`qubit-io` 的可选 adapter 接入。

## 安装

```toml
[dependencies]
qubit-io-binary = "0.9"
```

开发 checkout 请将 `rs-io-binary`、`rs-io`、`rs-codec` 和
`rs-codec-binary` 放在相邻目录，并直接引用本地 I/O checkout：

```toml
[dependencies]
qubit-io-binary = { version = "0.9", path = "../rs-io-binary" }
qubit-io = { version = "0.21", path = "../rs-io" }
```

下面的快速开始示例只需要 `qubit-io-binary`。如果要导入字节序或解码策略
类型，请另外添加 `qubit-codec` 或 `qubit-codec-binary`；如果要编写泛型
`ByteInput` 或 `ByteOutput` 约束，请另外添加 `qubit-io`。

## 快速开始：同步记录

标准库 `Read`、`Write` 实现（包括 `Cursor` 和 `Vec<u8>`）可通过 adapter
实现 `qubit-io` 抽象。

<!-- readme-quick-start:start -->
```rust
use std::io::Cursor;

use qubit_io_binary::BinaryReadExt;
use qubit_io_binary::BinaryWriteExt;
use qubit_io_binary::Leb128ReadExt;
use qubit_io_binary::Leb128WriteExt;

fn main() -> std::io::Result<()> {
    let mut bytes = Vec::new();
    bytes.write_u32_le(0x0102_0304)?;
    bytes.write_uleb_u64(300)?;
    let mut input = Cursor::new(bytes);
    assert_eq!(0x0102_0304, input.read_u32_le()?);
    assert_eq!(300, input.read_uleb_u64_non_strict()?);
    Ok(())
}
```
<!-- readme-quick-start:end -->

## 运行时无关的异步 API

异步方法统一使用 `_async` 后缀，因此一个类型可以同时暴露同步和异步流
API，而不会产生名字歧义。

<!-- readme-async:start -->
```rust
use qubit_io::{
    AsyncInput,
    AsyncOutput,
};
use qubit_io_binary::{
    AsyncBinaryReadExt,
    AsyncBinaryWriteExt,
};

async fn copy_header<I, O>(input: &mut I, output: &mut O) -> std::io::Result<()>
where
    I: AsyncInput<Item = u8> + Unpin,
    O: AsyncOutput<Item = u8> + Unpin,
{
    let version = input.read_u32_le_async().await?;
    output.write_u32_le_async(version).await
}
```
<!-- readme-async:end -->

这是仅用于编译检查的异步函数示例。应用应从自己的 executor 调用它；README fixture 不会运行此函数。

异步扩展方法只要求 `Unpin`，不额外要求运行时或 `Send`。这些操作不具备取消
安全性：丢弃尚未完成的读取 future 会保留已经消费的字节，丢弃尚未完成的写入
future 会在输出中留下已经写入的前缀。

## 核心能力

| 编码 | 同步 trait | 异步 trait |
| --- | --- | --- |
| Fixed-width 标量 | `BinaryReadExt`、`BinaryWriteExt` | `AsyncBinaryReadExt`、`AsyncBinaryWriteExt` |
| LEB128 | `Leb128ReadExt`、`Leb128WriteExt` | `AsyncLeb128ReadExt`、`AsyncLeb128WriteExt` |
| ZigZag | `ZigZagReadExt`、`ZigZagWriteExt` | `AsyncZigZagReadExt`、`AsyncZigZagWriteExt` |
| 带长度前缀的 UTF-8 | `StringReadExt`、`StringWriteExt` | `AsyncStringReadExt`、`AsyncStringWriteExt` |

同步 typed wrapper 包括 `BinaryReader`、`BinaryWriter`、`Leb128Reader`、
`Leb128Writer`、`ZigZagReader`、`ZigZagWriter` 及其 buffered 变体。它们以
`Input` / `Output` 为泛型边界，并不是基于 `std::io::Read` / `Write` 定义。

变长整数 reader 必须显式指定 `Strict` 或 `NonStrict` 策略类型。严格 reader
使用 `read_u64` 等简短方法名；宽松 reader 使用明确的
`read_u64_non_strict`（字符串方法同样如此）。

缓冲 reader 可通过 `into_parts` 同时取回底层输入与尚未消费的预取字节。只有读取窗口仍有效时，才能将该缓冲区与后续底层输入顺序拼接以继续逻辑流。未读预取字节存在时，失败的 seek 或位置查询可能丢弃该窗口；返回空缓冲区不能证明这些字节已被消费。恢复读取前，必须成功将 wrapper 或取出的底层输入定位到已知绝对恢复点；否则应从可信边界重新建立输入。

缓冲 writer 可通过 `into_parts` 同时取回底层输出与 `BufferedOutputRecovery`。原始排空写入失败且报告有效、精确的进度时，会返回原始错误、移除已确认前缀，并仅保留待处理后缀供重试。进度未知或超出请求范围、写入错误没有可用进度，或相关操作发生 unwind，都可能使状态变为 `Indeterminate`；外部副作用可能已发生，不要自动重放残留字节。排空时会重试 `Interrupted`；排空返回 `Ok(0)` 会产生可恢复的 `WriteZero` 并保留后缀；直接委托的大块写入返回 `Ok(0)` 时仍原样返回。进度只适用于该次原始写入。排空旧字节、转发原始写入和完成一个高层编码字段是不同操作；提前排空可能在新值被接收前失败，原始进度也不能证明多次写入的字段已完成。底层 flush 普通返回错误保留确定状态，可重试且不会重写已确认字节。这些方法不执行 I/O：正常完成时应显式 flush。`Indeterminate` 下后续 flush 会被拒绝且 `Drop` 跳过排空；确定状态下 `Drop` 会尽力排空并忽略错误。

Strict LEB128 方法会拒绝非 canonical 编码。字符串读取方法要求传入最大
payload 长度，以限制内存分配。持久化格式应优先使用固定宽度长度字段或
`u64` LEB128 长度，而不是依赖目标平台宽度的 `usize` helper。

连续读取很多字符串时，可以调用 `read_utf8_payload_into`（或对应的异步方法）并复用
调用方提供的 `Vec<u8>`，避免每条记录重新分配 payload 缓冲区。如果 UTF-8 校验失败，
该缓冲区会保留已收到的字节，便于诊断。

## 混合二进制流基准

下表是 2026-08-04 的 Criterion 运行结果。工作负载每轮包含 131,072 个按确定性随机
序列选择的 `u8`、`i32`、`u64` 和多字节 UTF-8 字符串字段。完整命令和环境记录在
[`benches/results/2026-08-04-mixed-binary-pipeline.md`](benches/results/2026-08-04-mixed-binary-pipeline.md)。
可复用 payload 缓冲区的对比记录在
[`benches/results/2026-08-07-string-buffer-reuse.md`](benches/results/2026-08-07-string-buffer-reuse.md)。
内存混合流水线的对比记录在
[`benches/results/2026-10-24-memory-mixed-binary-pipeline-correction.md`](benches/results/2026-10-24-memory-mixed-binary-pipeline-correction.md)。
它用于比较缓冲策略，不构成可移植的性能承诺。

缓冲的主要收益来自减少高成本底层流上的小读写。对于 `Cursor` 等内存流或已经带缓冲的流，
应先比较 extension 路径，再决定是否增加一层缓冲。链接中的[内存修正报告](benches/results/2026-10-24-memory-mixed-binary-pipeline-correction.md)
显示，该次测量中 buffered 路径更慢；这不构成普遍性能排名。具体选型见[用户指南](doc/user_guide.zh_CN.md)。

benchmark 套件分为多个层次：`micro_binary_pipeline` 使用会产生短写的内存流，
`memory_mixed_binary_pipeline` 在不引入文件系统影响的情况下比较混合记录，
`prod_*` 系列测量基于文件的端到端流水线，`async_binary_pipeline` 则单独测量
运行时无关的异步 adapter。设置 `QUBIT_IO_STREAM_BENCH_GROUP` 可一次运行一个分组，
从而区分 adapter、缓冲和文件系统的成本。

| 场景 | 时间 | 吞吐量 | 相对裸 extension |
| --- | ---: | ---: | ---: |
| 写入：裸 extension | 65.19 ms | 2.01 M fields/s | 1.0× |
| 写入：extension + `BufWriter` | 4.04 ms | 32.44 M fields/s | 16.1× |
| 写入：`BufferedBinaryWriter` | 3.70 ms | 35.40 M fields/s | 17.6× |
| 读取：裸 extension | 46.80 ms | 2.80 M fields/s | 1.0× |
| 读取：extension + `BufReader` | 3.64 ms | 36.01 M fields/s | 12.9× |
| 读取：`BufferedBinaryReader` | 3.46 ms | 37.90 M fields/s | 13.5× |

本次运行中，buffered wrapper 相比对应的外部缓冲 extension 路径，写入约快 9%，
读取约快 5%。

## 边界与延伸阅读

- `qubit-codec-binary` 负责缓冲区级二进制算法；
- `qubit-io` 负责通用同步流和运行时无关的异步流；
- `qubit-io-binary` 组合两者，不负责文件系统，也不绑定异步运行时。

本 crate 适用于既有流上的二进制值，不负责打开文件，也不拥有异步运行时。需要实战
场景教程时，请参阅[中文用户指南](doc/user_guide.zh_CN.md)或
[English user guide](doc/user_guide.md)；全部公开项目请参阅
[API 文档](https://docs.rs/qubit-io-binary)。

## 测试

```bash
# 使用默认 feature 集运行测试
cargo test

# 使用已提交的锁文件运行 README quick-start fixture
cargo run --locked --manifest-path tests/fixtures/readme_quick_start/Cargo.toml

# 使用项目声明的全部 feature 运行测试
cargo test --all-features

# 运行项目 CI 检查
./.infra/bin/ci-check.sh

# 检查代码覆盖率
./.infra/bin/coverage.sh
```

## 许可证

Copyright (c) 2025 - 2026. Haixing Hu. All rights reserved.

本项目基于 Apache License 2.0 授权。完整许可证文本请参阅
[LICENSE](LICENSE)。

## 贡献

欢迎贡献。请遵循 Rust API 指南，及时更新公共 API 文档与测试，并在提交
Pull Request 前运行 `./.infra/bin/align-ci.sh`格式化代码，运行`./.infra/bin/ci-check.sh`对齐CI要求。

## 作者

**Haixing Hu** - *Qubit Co. Ltd.*

仓库地址：[https://github.com/qubit-ltd/rs-io-binary](https://github.com/qubit-ltd/rs-io-binary)
