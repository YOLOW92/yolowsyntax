# Benchmarks: `yolowsyntax` vs C `tree-sitter`

Compares `yolowsyntax` `0.2.1` (pure Rust, `#![deny(unsafe_op_in_unsafe_fn)]`, runtime AVX2/SSSE3/SSE2 & NEON dispatch) against the official C `tree-sitter` runtime (`tree-sitter` 0.26.13 + upstream grammar crates) on official grammar test corpora, ~64 KiB corpus-concatenated inputs, standalone real-world open-source files, outline extraction overhead, cold table load latency, and single-process peak RSS.

## Environment

- CPU: Intel Core i7-10700 (AVX2, pinned to CPU 4 via `taskset -c 4`)
- OS: Linux 7.0.0-44-generic x86_64
- Rust: `rustc 1.99.0` (`--release`, `lto = "fat"`, `codegen-units = 1`)
- Reference crates: `tree-sitter = 0.26.13`, `tree-sitter-c = 0.24.2`, `tree-sitter-go = 0.25.0`, `tree-sitter-java = 0.23.5`, `tree-sitter-python = 0.25.0`, `tree-sitter-javascript = 0.25.0`, `tree-sitter-typescript = 0.23.2`, `tree-sitter-rust = 0.24.2`, `tree-sitter-bash = 0.25.1`

## Reproduction

```bash
# 1. Fetch official test/corpus files (commits in ../THIRD-PARTY.md) and 8 pinned OSS source files
python3 benchmarks/fetch_corpus.py

# 2. Build comparison runner (independent Cargo project under benchmarks/compare)
cd benchmarks/compare && cargo build --release

# 3. Official corpus pass rates (8-lang 1v1 and all 41 languages)
taskset -c 4 ./target/release/yolowsyntax-compare corpus ../corpus
taskset -c 4 ./target/release/yolowsyntax-compare all-corpus ../corpus

# 4. ~64 KiB corpus-concatenated throughput (with parity and outline checks)
taskset -c 4 ./target/release/yolowsyntax-compare bench ../corpus 64 25
taskset -c 4 ./target/release/yolowsyntax-compare all-bench ../corpus 64 15

# 5. Standalone real-world OSS single-file benchmark (31 KiB - 176 KiB)
taskset -c 4 ./target/release/yolowsyntax-compare real-bench ../corpus 25

# 6. Single-process peak RSS (VmHWM in KiB)
python3 ../run_rss.py
python3 ../run_rss.py --all
```

## Results

### 1. Official Corpus Pass Rate (higher is better)

Across the 41 pinned upstream `test/corpus` suites (`5,897` parsed cases):
- **Active cases**: **5,875 / 5,875 (100.00%)** passed (`0` failed), consisting of `5,844` S-expression matches and `31` expected `:error` cases (verified via `has_error()`).
- **Skipped cases**: **22** cases skipped solely due to `:language(...)` mismatches in shared multi-dialect test directories (`typescript`: 1, `tsx`: 1, `php`: 2, `ocaml`: 18).
- **Runner skip policy**: The runner also skips `:skip`, `:cst`, and platform-excluded `:platform(...)` directives (`0` occurrences in these 41 pinned suites).

| Language | Active Cases | `yolowsyntax` | C `tree-sitter` | Skipped (`:language`) | Notes |
|---|---:|---:|---:|---:|---|
| C | 85 | **85 / 85 (100.00%)** | 85 / 85 (100.00%) | 0 | Exact S-expression match |
| Go | 67 | **67 / 67 (100.00%)** | 67 / 67 (100.00%) | 0 | Exact S-expression match |
| Java | 108 | **108 / 108 (100.00%)** | 108 / 108 (100.00%) | 0 | Exact S-expression match |
| Python | 117 | **117 / 117 (100.00%)** | 25 / 117 (21.37%)* | 0 | \*`tree-sitter-python` 0.25.0 + `tree-sitter` 0.26.13 `to_sexp()` wraps statements in `(expression_statement ...)`, whereas `yolowsyntax` matches the `26855ea` corpus verbatim |
| JavaScript | 116 | **116 / 116 (100.00%)** | 116 / 116 (100.00%) | 0 | Exact S-expression match |
| TypeScript | 111 | **111 / 111 (100.00%)** | 111 / 111 (100.00%) | 1 | 1 `:language(tsx)` case skipped |
| Rust | 151 | **151 / 151 (100.00%)** | 151 / 151 (100.00%) | 0 | Exact S-expression match |
| Bash | 100 | **100 / 100 (100.00%)** | 100 / 100 (100.00%) | 0 | Exact S-expression match |
| **8-Lang Total** | **855** | **855 / 855 (100.00%)** | — | **1** | — |

### 2. Parse Speed & Outline Check (~64 KiB Corpus-Concatenated Inputs, median of 25 rounds)

Inputs are synthesized by concatenating valid upstream `test/corpus` snippets up to ~64 KiB. `yolowsyntax-compare` asserts `!truncated`, checks `has_error()` parity against C `tree-sitter`, compares field-stripped S-expressions (`parity`), and reports whether `outline()` returned `some(symbols)` (with lossless `sections` reconstruction verified) or `none`.

> Note: These `2.73×–5.25×` numbers measure ~64 KiB concatenated corpus snippets on this hardware (`i7-10700`, `tree-sitter 0.26.13`); see Section 3 below for real-world standalone source files.

| Language | Bytes | Cold Load (ms ↓) | `yolowsyntax` parse (ms ↓) | C `tree-sitter` parse (ms ↓) | `yolowsyntax` `outline` (ms ↓) | `yolowsyntax` (MB/s ↑) | C `tree-sitter` (MB/s ↑) | Speed (`ts / yolow` ↑) | Parity | `outline` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|---|
| C | 65,614 | 1.996 | **4.196** | 22.012 | 4.705 | **14.91** | 2.84 | **5.25×** | `exact` | `some(361)` |
| Go | 65,623 | 0.572 | **4.259** | 11.745 | 4.730 | **14.69** | 5.33 | **2.76×** | `exact(both_err)` | `some(724)` |
| Java | 65,597 | 0.739 | **2.976** | 9.656 | 3.401 | **21.02** | 6.48 | **3.24×** | `exact` | `some(615)` |
| Python | 65,699 | 0.846 | **5.209** | 16.274 | 5.727 | **12.03** | 3.85 | **3.12×** | `both_err_diff` | `some(255)` |
| JavaScript | 65,647 | 0.623 | **4.789** | 14.305 | 5.586 | **13.07** | 4.38 | **2.99×** | `exact(both_err)` | `some(253)` |
| TypeScript | 65,615 | 1.560 | **4.594** | 12.552 | 5.316 | **13.62** | 4.99 | **2.73×** | `exact(both_err)` | `some(902)` |
| Rust | 65,557 | 2.272 | **4.636** | 14.551 | 5.127 | **13.49** | 4.30 | **3.14×** | `exact(both_err)` | `some(722)` |
| Bash | 65,979 | 2.370 | **9.331** | 27.796 | 9.531 | **6.74** | 2.26 | **2.98×** | `both_err_diff` | `none` |

### 3. Real-World Open-Source Files (`real-bench`, median of 25 rounds)

Standalone source files (31 KiB – 176 KiB) fetched from pinned upstream tags in `benchmarks/fetch_corpus.py`:
- `c`: `tree-sitter` `v0.25.3` (`lib/src/parser.c`, both runtimes encounter identical unexpanded macro syntax errors -> `exact(both_err)`)
- `go`: `golang/go` `go1.23.0` (`src/encoding/json/decode.go`)
- `java`: `google/guava` `v33.3.1` (`ImmutableList.java`)
- `python`: `python/cpython` `v3.13.0` (`Lib/argparse.py`; `clean(py_expr_stmt)` reflects the `expression_statement` wrapper difference in upstream `tree-sitter-python`, zero errors on either parser)
- `javascript`: `moment/moment` `2.30.1` (`moment.js`; wraps the library inside a top-level UMD IIFE, so `outline()` finds 0 top-level definitions and returns `none`)
- `typescript`: `colinhacks/zod` `v3.23.8` (`src/types.ts`)
- `rust`: `BurntSushi/ripgrep` `14.1.1` (`crates/searcher/src/searcher/mod.rs`)
- `bash`: `nvm-sh/nvm` `v0.40.1` (`nvm.sh`; wraps the entire script inside a top-level `{ ... }` compound block, so `outline()` returns `none`)

| Language | Bytes | Cold Load (ms ↓) | `yolowsyntax` parse (ms ↓) | C `tree-sitter` parse (ms ↓) | `yolowsyntax` `outline` (ms ↓) | `yolowsyntax` (MB/s ↑) | C `tree-sitter` (MB/s ↑) | Speed (`ts / yolow` ↑) | Parity | `outline` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|---|
| C (`parser.c`) | 78,797 | 2.094 | **2.051** | 14.911 | 2.156 | **36.64** | 5.04 | **7.27×** | `exact(both_err)` | `some(59)` |
| Go (`decode.go`) | 36,112 | 0.474 | **1.805** | 4.609 | 1.911 | **19.08** | 7.47 | **2.55×** | `exact` | `some(38)` |
| Java (`ImmutableList.java`) | 31,280 | 0.721 | **0.639** | 2.104 | 0.710 | **46.68** | 14.18 | **3.29×** | `exact` | `some(85)` |
| Python (`argparse.py`) | 102,236 | 0.836 | **2.637** | 9.760 | 2.746 | **36.98** | 9.99 | **3.70×** | `clean(py_expr_stmt)` | `some(161)` |
| JavaScript (`moment.js`) | 176,435 | 0.604 | **5.113** | 19.203 | 5.190 | **32.91** | 8.76 | **3.76×** | `exact` | `none` |
| TypeScript (`types.ts`) | 153,859 | 1.551 | **7.717** | 21.475 | 8.114 | **19.01** | 6.83 | **2.78×** | `exact` | `some(372)` |
| Rust (`searcher/mod.rs`) | 39,771 | 1.734 | **0.727** | 2.585 | 0.823 | **52.19** | 14.67 | **3.56×** | `exact` | `some(72)` |
| Bash (`nvm.sh`) | 148,844 | 2.163 | **5.391** | 36.858 | 5.524 | **26.33** | 3.85 | **6.84×** | `exact` | `none` |

### 4. Single-Process Peak RSS (`VmHWM`, KiB ↓)

| Language | `yolowsyntax` (KiB ↓) | C `tree-sitter` (KiB ↓) |
|---|---:|---:|
| C | 8,376 | **6,068** |
| Go | 7,468 | **6,348** |
| Java | 7,040 | **6,160** |
| Python | 8,860 | **7,696** |
| JavaScript | 7,828 | **6,660** |
| TypeScript | 8,088 | **7,440** |
| Rust | 9,876 | **7,608** |
| Bash | 10,020 | **9,064** |

*Note*: Both runs execute inside the `yolowsyntax-compare` binary (which links all 41 Zstd-compressed `.pslg.z` tables plus the 8 C grammar crates). The ~0.6–2.3 MiB difference reflects `yolowsyntax` lazily decompressing its `.pslg.z` table and building an owned heap `Language` (plus up to 768 KiB dense state LUT) on first use (`OnceLock`), whereas the C grammar crates place their parse tables directly in static `.rodata`.

### 5. All 41 Languages (`all-corpus`, `all-bench 64 15`, `run_rss.py --all`)

All **5,875 / 5,875 (100.00%)** active corpus test cases pass across all 41 grammars (`22` `:language(...)` skips: `typescript` 1, `tsx` 1, `php` 2, `ocaml` 18). For the 9 markup/config grammars without symbol rules (`css`, `html`, `svelte`, `nix`, `dockerfile`, `make`, `scheme`, `hcl`, `vue`), `outline()` short-circuits in O(1) before parsing (`0.000 ms`), while `api::parse()` parses the full syntax tree.

| Language | Corpus Pass | Skipped | Cold Load (ms ↓) | `parse` (ms ↓) | `outline` (ms ↓) | Throughput (MB/s ↑) | `has_error` | `outline` | Peak RSS (KiB ↓) |
|---|---:|---:|---:|---:|---:|---:|---|---|---:|
| `c` | 85 / 85 (100.00%) | 0 | 2.405 | 4.595 | 5.037 | 13.62 | `false` | `some(361)` | 8,376 |
| `cpp` | 198 / 198 (100.00%) | 0 | 8.612 | 5.828 | 6.420 | 10.77 | `false` | `some(466)` | 15,816 |
| `csharp` | 179 / 179 (100.00%) | 0 | 5.153 | 7.485 | 8.069 | 8.36 | `true` | `some(473)` | 12,604 |
| `go` | 67 / 67 (100.00%) | 0 | 0.477 | 4.228 | 4.692 | 14.80 | `true` | `some(724)` | 7,484 |
| `java` | 108 / 108 (100.00%) | 0 | 0.698 | 2.921 | 3.372 | 21.42 | `false` | `some(615)` | 7,096 |
| `javascript` | 116 / 116 (100.00%) | 0 | 0.591 | 4.882 | 5.385 | 12.82 | `true` | `some(253)` | 7,900 |
| `typescript` | 111 / 111 (100.00%) | 1 | 1.490 | 4.553 | 5.341 | 13.75 | `true` | `some(902)` | 8,148 |
| `tsx` | 111 / 111 (100.00%) | 1 | 1.632 | 4.509 | 5.321 | 13.88 | `true` | `some(902)` | 8,216 |
| `php` | 146 / 146 (100.00%) | 2 | 1.324 | 8.888 | 9.428 | 7.04 | `true` | `some(314)` | 9,628 |
| `python` | 117 / 117 (100.00%) | 0 | 0.829 | 5.233 | 5.565 | 11.97 | `true` | `some(255)` | 8,856 |
| `rust` | 151 / 151 (100.00%) | 0 | 1.668 | 4.601 | 5.184 | 13.59 | `true` | `some(722)` | 9,772 |
| `lua` | 37 / 37 (100.00%) | 0 | 0.130 | 0.260 | 0.266 | 241.33 | `true` | `none` | 3,744 |
| `bash` | 100 / 100 (100.00%) | 0 | 2.457 | 9.209 | 9.320 | 6.83 | `true` | `none` | 10,004 |
| `ruby` | 291 / 291 (100.00%) | 0 | 2.125 | 0.315 | 0.396 | 198.54 | `false` | `some(76)` | 7,488 |
| `kotlin` | 1413 / 1413 (100.00%) | 0 | 12.498 | 9.627 | 10.255 | 6.56 | `true` | `some(793)` | 21,656 |
| `css` | 40 / 40 (100.00%) | 0 | 0.277 | 2.487 | 0.000 | 25.13 | `false` | `none` | 6,380 |
| `html` | 20 / 20 (100.00%) | 0 | 0.065 | 3.909 | 0.000 | 16.00 | `false` | `none` | 6,060 |
| `objc` | 75 / 75 (100.00%) | 0 | 5.001 | 4.287 | 4.628 | 14.59 | `false` | `some(257)` | 11,676 |
| `dart` | 205 / 205 (100.00%) | 0 | 1.364 | 15.538 | 15.802 | 4.02 | `true` | `none` | 12,732 |
| `julia` | 63 / 63 (100.00%) | 0 | 4.555 | 6.130 | 6.889 | 10.22 | `false` | `some(480)` | 13,912 |
| `nix` | 54 / 54 (100.00%) | 0 | 0.186 | 4.219 | 0.000 | 14.82 | `true` | `none` | 6,204 |
| `dockerfile` | 113 / 113 (100.00%) | 0 | 0.182 | 2.991 | 0.000 | 20.92 | `true` | `none` | 6,320 |
| `ocaml` | 86 / 86 (100.00%) | 18 | 6.415 | 3.102 | 3.158 | 20.16 | `true` | `none` | 13,416 |
| `elixir` | 293 / 293 (100.00%) | 0 | 5.144 | 9.041 | 9.744 | 6.92 | `true` | `some(138)` | 14,400 |
| `r` | 89 / 89 (100.00%) | 0 | 0.839 | 21.230 | 21.691 | 2.96 | `true` | `none` | 11,332 |
| `svelte` | 45 / 45 (100.00%) | 0 | 0.116 | 23.906 | 0.000 | 2.62 | `false` | `none` | 11,992 |
| `solidity` | 126 / 126 (100.00%) | 0 | 0.785 | 2.059 | 2.589 | 30.40 | `false` | `some(1216)` | 6,960 |
| `groovy` | 87 / 87 (100.00%) | 0 | 0.947 | 5.835 | 6.219 | 10.72 | `true` | `some(234)` | 10,500 |
| `make` | 117 / 117 (100.00%) | 0 | 0.376 | 2.067 | 0.000 | 30.30 | `false` | `none` | 6,392 |
| `scheme` | 41 / 41 (100.00%) | 0 | 0.286 | 3.982 | 0.000 | 15.70 | `true` | `none` | 7,284 |
| `commonlisp` | 42 / 42 (100.00%) | 0 | 1.411 | 3.205 | 3.472 | 19.51 | `false` | `some(70)` | 9,012 |
| `pascal` | 88 / 88 (100.00%) | 0 | 1.055 | 3.538 | 3.575 | 17.78 | `true` | `none` | 8,464 |
| `gleam` | 79 / 79 (100.00%) | 0 | 0.651 | 5.296 | 5.710 | 11.82 | `false` | `some(492)` | 7,740 |
| `powershell` | 165 / 165 (100.00%) | 0 | 1.592 | 3.753 | 3.976 | 16.67 | `false` | `some(234)` | 9,632 |
| `cmake` | 68 / 68 (100.00%) | 0 | 0.168 | 4.716 | 5.038 | 13.25 | `false` | `some(130)` | 8,020 |
| `erlang` | 230 / 230 (100.00%) | 0 | 0.614 | 14.143 | 14.192 | 4.42 | `true` | `none` | 12,368 |
| `hcl` | 102 / 102 (100.00%) | 0 | 0.465 | 3.644 | 0.000 | 17.61 | `true` | `none` | 8,192 |
| `vue` | 10 / 10 (100.00%) | 0 | 0.076 | 1.836 | 0.000 | 34.05 | `true` | `none` | 5,740 |
| `d` | 218 / 218 (100.00%) | 0 | 3.595 | 0.272 | 0.307 | 230.27 | `false` | `some(18)` | 10,104 |
| `elm` | 119 / 119 (100.00%) | 0 | 0.584 | 0.897 | 0.908 | 69.91 | `true` | `none` | 5,108 |
| `verilog` | 70 / 70 (100.00%) | 0 | 6.935 | 6.202 | 6.924 | 10.08 | `false` | `some(860)` | 14,248 |
| **Total (41 langs)** | **5,875 / 5,875 (100.00%)** | **22** | **0.065–12.498** | **0.260–23.906** | **0.000–21.691** | **2.62–241.33** | — | — | **3,744–21,656** |
