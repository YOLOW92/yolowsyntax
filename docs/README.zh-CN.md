<div align="center">

# yolowsyntax

**纯 Rust 硬件加速 tree-sitter 解析运行时与 41 种语言代码大纲提取器**

[**English**](../README.md) · [**简体中文**](README.zh-CN.md) · [**性能评测**](../benchmarks/README.md) · [**更新日志**](../CHANGELOG.md)

[![Crates.io](https://img.shields.io/crates/v/yolowsyntax.svg)](https://crates.io/crates/yolowsyntax)
[![Docs.rs](https://docs.rs/yolowsyntax/badge.svg)](https://docs.rs/yolowsyntax)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](../LICENSE)
[![Rust: 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)](../Cargo.toml)

</div>

兼容离线转换语法表与纯 Rust 移植外部扫描器的硬件自适应解析运行时，从 [PageSift](https://github.com/YOLOW92/pagesift) 独立拆出并以 **MIT 协议**开源（内嵌上游语法与扫描器的 MIT / Apache-2.0 版权归属见 [THIRD-PARTY.md](../THIRD-PARTY.md)）。编译期无需 C 编译器、采用 `#![deny(unsafe_op_in_unsafe_fn)]` 逐块审计的 SIMD 加速原语与位一致标量回退、运行时仅依赖纯 Rust 编写的 [`yolowzstd`](https://crates.io/crates/yolowzstd) `0.3.1`，内嵌 **41 种语言**的 Zstd 压缩语法表（按需懒解压）与直扫 Arena 的结构化代码大纲提取。

---

## 一览

- **零 C 工具链，硬件自适应纯 Rust**：无需 `cc`、`bindgen` 或 C FFI；采用 `#![deny(unsafe_op_in_unsafe_fn)]`，运行时动态分发 x86-64 AVX2/SSSE3/SSE2 与 AArch64 NEON 内核并提供位一致标量回退，附 Linux `PROT_NONE` MMU 护卫页零越界读测试（MSRV `1.89+`，已在 Linux x86-64、Windows x86-64 与 macOS AArch64 验证编译）。
- **41 种内嵌语言，按需 Zstd 懒解压**：内置经 `yolowzstd 0.3.1` Level-22 压缩的 `.pslg.z` 语法表（41 门语言合计 `4.30 MiB`，`.crate` 包 `3.95 MiB`）及对应外部扫描器的纯 Rust 移植，面向一次性（`&[u8]`）解析；只有实际调用到的语言才会通过 `OnceLock` 零拷贝流式加载并缓存（冷加载 `0.065–12.498 ms`）。
- **定位与边界**：支持的是这 **41 门内嵌语法** 的离线转换表与移植扫描器，不等同于完整兼容 C 版 `tree-sitter` 全部 API，不支持动态加载任意第三方 C `parser.c` / 外部扫描器、Query 查询语言或增量编辑重解析（`tree.edit`）。
- **官方 Corpus 5,875 / 5,875（100.00%）活跃用例全通过**：覆盖 41 门固定版本上游 `test/corpus` 的 `5,875` 条活跃用例全部通过（`0` 失败；含 `5,844` 条 S 表达式精确匹配与 `31` 条 `:error` 错误树校验）；`22` 条因多方言共享测试集里的 `:language(...)` 不匹配而跳过（`typescript` 1、`tsx` 1、`php` 2、`ocaml` 18），另跑测器也会跳过 `:skip`、`:cst` 与非当前平台 `:platform(...)` 用例（当前 41 套中均为 `0` 条）。
- **直扫 Arena 代码大纲提取（`outline`）**：对 32 门带符号定义规则的语言直接遍历解析 Arena（不构造中间树、不深入函数体）提取 `symbols`、`imports` 与无损拼接的 `sections`；其余 9 门标记/配置语法仍可通过 `api::parse()` 解析语法树，但 `outline()` 会在 O(1) 短路直接返回 `None`。
- **协作式资源预算（`Limits`）**：在解析热路径与词法/扫描器中协作式检查最大栈深、GLR 版本数（默认 `max_versions = 6`）、节点数（默认 `4,000,000`）、步数预算与可选墙钟超时（默认 `max_millis = 0` 表示关闭），超限时丢弃大 Arena 并返回极小的 `truncated` 退化树。注：这属于单进程内的协作式预算控制，**不是**操作系统或 cgroup 级别的内存隔离，也不能承诺所有任意输入在调用前或外部分配阶段绝对不会触发 OOM。

---

## 缘起

在 [PageSift](https://github.com/YOLOW92/pagesift) 为 LLM 和 RAG 管线接入源代码抽取时，我们希望按真实语法边界（顶层函数、类、结构体、Trait、导入语句）切分代码文件，而不是生硬地按行数截断。

传统 C 版 `tree-sitter` 生态需要构建机配备 C 编译器、链接几十个 `parser.c` 与 `scanner.c` 编译单元；而我们不需要 IDE 式的增量编辑，只需要一个**一次性解析、可设预算边界、零 C 依赖的纯 Rust 运行时**。

于是有了 `yolowsyntax`：
1. **离线语法表转换器（`ts-convert`）**：从上游各语法的 `parser.c` 离线生成紧凑的 Zstd Level-22 `.pslg.z` 压缩表，运行时仅在首次用到某种语言时由 `yolowzstd` 懒解压并流式填充稠密/稀疏查找表。
2. **硬件协同 Elkhound 混合 LR(1)/GLR 运行时（`#![deny(unsafe_op_in_unsafe_fn)]`）**：融合 Moore 因子化与 Mealy 汇融合词法机、2-nibble `vpshufb`/`vqtbl1q_u8` SIMD 自环批量扫描、DFS 编译的 O(1) 关键字哈希表、半缓存行 `32 B` `Node` 冷热分离、`8 B` 栈边、全循环 AVX2 特化、纯 Rust 外部扫描器以及协作式 `Limits`。
3. **直扫 Arena 无损代码大纲层（`outline`）**：在不分配中间树与不深入函数体的前提下提取顶层与类型内符号、导入声明，以及严格拼回原文的 `sections`。

---

## 安装

```toml
[dependencies]
yolowsyntax = "0.2"
```

如需离线语法表转换及 corpus/parse 命令行工具（`ts-convert`、`ts-corpus`、`ts-parse`）：

```toml
[dependencies]
yolowsyntax = { version = "0.2", features = ["tools"] }
```

---

## `outline()` 的语言适用范围与返回 `None` 条件

- **`symbols`**：提取顶层声明以及直接位于类型容器（`struct`、`class`、`trait`、`impl`、`interface`、`enum` 等）或单文件模块内的方法/构造器/字段；最多保留 `2,000` 个符号。
- **`imports`**：提取导入/引用声明；最多保留 `500` 条。
- **`sections`**：按顶层符号锚点切成首尾相接的字节区间（前置非符号内容 `title: None`），返回 `Some` 时按顺序拼接严格等于原源码。
- **返回 `None` 的条件**：未知语言标记、空输入或超过 `2 MiB`、解析超限或超过内置 `3,000 ms` 协作超时（`truncated`）、错误节点字节占比超过 `20%`、9 门无符号提取规则的语法（`html`、`css`、`vue`、`svelte`、`nix`、`dockerfile`、`make`、`scheme`、`hcl`），或最终未提取到任何 `symbols`（例如纯表达式文件、或全部定义包在顶层 IIFE / `{ ... }` 语句块内）。

---

## 评测摘要

在 **Intel Core i7-10700**（`taskset -c 4` 绑核，AVX2）、**Linux 7.0.0-44-generic x86-64**、**`rustc 1.99.0`**（`--release`, `lto = "fat"`, `codegen-units = 1`, `yolowsyntax 0.2.1`）环境下，对比 **`tree-sitter 0.26.13`** 与官方 C 语法 crate（25 轮交替运行取中位数，并检验 `has_error()` 与 S 表达式等价性；RSS `3,744–21,656 KiB` 与 41 语言完整表格见 [`benchmarks/README.md`](../benchmarks/README.md)）。

### ~64 KiB Corpus 拼接基准（历史可比基线，特定硬件与合成负载）

下列 **2.73×–5.25×** 加速比测自上述硬件与配置下的 ~64 KiB 官方 `test/corpus` 片段拼接输入，不代表所有真实代码场景的普遍比例：

| 语言 | 活跃 Corpus 通过率 | `yolowsyntax` 解析 (ms ↓) | C `tree-sitter` 解析 (ms ↓) | `yolowsyntax` `outline` (ms ↓) | 速度比 (`ts / yolow` ↑) | 等价性 / `outline` |
|---|---:|---:|---:|---:|---:|---|
| C | **85 / 85 (100%)** | **4.196** | 22.012 | 4.705 | **5.25×** | `exact` / `some(361)` |
| Go | **67 / 67 (100%)** | **4.259** | 11.745 | 4.730 | **2.76×** | `exact(both_err)` / `some(724)` |
| Java | **108 / 108 (100%)** | **2.976** | 9.656 | 3.401 | **3.24×** | `exact` / `some(615)` |
| Python | **117 / 117 (100%)** | **5.209** | 16.274 | 5.727 | **3.12×** | `both_err_diff` / `some(255)` |
| JavaScript | **116 / 116 (100%)** | **4.789** | 14.305 | 5.586 | **2.99×** | `exact(both_err)` / `some(253)` |
| TypeScript | **111 / 111 (100%)** | **4.594** | 12.552 | 5.316 | **2.73×** | `exact(both_err)` / `some(902)` |
| Rust | **151 / 151 (100%)** | **4.636** | 14.551 | 5.127 | **3.14×** | `exact(both_err)` / `some(722)` |
| Bash | **100 / 100 (100%)** | **9.331** | 27.796 | 9.531 | **2.98×** | `both_err_diff` / `none` |

### 真实开源单文件对比（31 KiB – 176 KiB，`real-bench`）

| 语言（文件） | 字节 | `yolowsyntax` 解析 (ms ↓) | C `tree-sitter` 解析 (ms ↓) | `yolowsyntax` `outline` (ms ↓) | 速度比 (`ts / yolow` ↑) | 等价性 / `outline` |
|---|---:|---:|---:|---:|---:|---|
| C (`parser.c`) | 78,797 | **2.051** | 14.911 | 2.156 | **7.27×** | `exact(both_err)` / `some(59)` |
| Go (`decode.go`) | 36,112 | **1.805** | 4.609 | 1.911 | **2.55×** | `exact` / `some(38)` |
| Java (`ImmutableList.java`) | 31,280 | **0.639** | 2.104 | 0.710 | **3.29×** | `exact` / `some(85)` |
| Python (`argparse.py`) | 102,236 | **2.637** | 9.760 | 2.746 | **3.70×** | `clean(py_expr_stmt)` / `some(161)` |
| JavaScript (`moment.js`) | 176,435 | **5.113** | 19.203 | 5.190 | **3.76×** | `exact` / `none` |
| TypeScript (`types.ts`) | 153,859 | **7.717** | 21.475 | 8.114 | **2.78×** | `exact` / `some(372)` |
| Rust (`searcher/mod.rs`) | 39,771 | **0.727** | 2.585 | 0.823 | **3.56×** | `exact` / `some(72)` |
| Bash (`nvm.sh`) | 148,844 | **5.391** | 36.858 | 5.524 | **6.84×** | `exact` / `none` |

---

## 许可证

MIT License — 详见 [LICENSE](../LICENSE)、[THIRD-PARTY.md](../THIRD-PARTY.md)（含上游 MIT 与 Apache-2.0 语法表及扫描器归属声明）与 [UPSTREAM.md](../UPSTREAM.md)。
