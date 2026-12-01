# Benchmarks: `yolowsyntax` vs C `tree-sitter`

Compares `yolowsyntax` `0.2.0` (pure Rust, `#![deny(unsafe_op_in_unsafe_fn)]`, runtime AVX2/SSSE3/SSE2 & NEON dispatch) against the official C `tree-sitter` runtime (`tree-sitter` 0.26.13 + upstream grammar crates) on official grammar test corpora, ~64 KiB corpus-concatenated inputs, standalone real-world open-source files, outline extraction overhead, cold table load latency, and single-process peak RSS.

## Environment

- CPU: Intel Core i7-10700 (AVX2, pinned to CPU 4 via `taskset -c 4`)
- OS: Linux 7.0.0-43-generic x86_64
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

> Note: These `2.80×–5.46×` numbers measure ~64 KiB concatenated corpus snippets on this hardware (`i7-10700`, `tree-sitter 0.26.13`); see Section 3 below for real-world standalone source files.

| Language | Bytes | Cold Load (ms ↓) | `yolowsyntax` parse (ms ↓) | C `tree-sitter` parse (ms ↓) | `yolowsyntax` `outline` (ms ↓) | `yolowsyntax` (MB/s ↑) | C `tree-sitter` (MB/s ↑) | Speed (`ts / yolow` ↑) | Parity | `outline` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|---|
| C | 65,614 | 2.269 | **3.856** | 21.048 | 4.293 | **16.23** | 2.97 | **5.46×** | `exact` | `some(361)` |
| Go | 65,623 | 0.514 | **3.808** | 11.136 | 4.343 | **16.43** | 5.62 | **2.92×** | `exact(both_err)` | `some(724)` |
| Java | 65,597 | 0.957 | **2.765** | 9.141 | 3.191 | **22.62** | 6.84 | **3.31×** | `exact` | `some(615)` |
| Python | 65,699 | 0.827 | **4.881** | 15.624 | 5.271 | **12.84** | 4.01 | **3.20×** | `both_err_diff` | `some(255)` |
| JavaScript | 65,647 | 0.639 | **4.626** | 13.738 | 5.062 | **13.53** | 4.56 | **2.97×** | `exact(both_err)` | `some(253)` |
| TypeScript | 65,615 | 1.679 | **4.252** | 11.893 | 4.973 | **14.72** | 5.26 | **2.80×** | `exact(both_err)` | `some(902)` |
| Rust | 65,557 | 1.856 | **4.334** | 13.891 | 4.854 | **14.43** | 4.50 | **3.21×** | `exact(both_err)` | `some(722)` |
| Bash | 65,979 | 2.700 | **8.699** | 26.799 | 8.783 | **7.23** | 2.35 | **3.08×** | `exact(both_err)` | `some(2)` |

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
| C (`parser.c`) | 78,797 | 2.300 | **1.865** | 14.066 | 1.971 | **40.30** | 5.34 | **7.54×** | `exact(both_err)` | `some(59)` |
| Go (`decode.go`) | 36,112 | 0.498 | **1.700** | 4.609 | 1.752 | **20.26** | 7.47 | **2.71×** | `exact` | `some(38)` |
| Java (`ImmutableList.java`) | 31,280 | 0.720 | **0.609** | 2.107 | 0.674 | **48.98** | 14.16 | **3.46×** | `exact` | `some(85)` |
| Python (`argparse.py`) | 102,236 | 0.829 | **2.590** | 9.678 | 2.675 | **37.65** | 10.07 | **3.74×** | `clean(py_expr_stmt)` | `some(161)` |
| JavaScript (`moment.js`) | 176,435 | 0.633 | **5.016** | 19.178 | 5.016 | **33.55** | 8.77 | **3.82×** | `exact` | `none` |
| TypeScript (`types.ts`) | 153,859 | 1.500 | **7.077** | 20.494 | 7.440 | **20.73** | 7.16 | **2.90×** | `exact` | `some(372)` |
| Rust (`searcher/mod.rs`) | 39,771 | 1.689 | **0.710** | 2.600 | 0.795 | **53.46** | 14.59 | **3.66×** | `exact` | `some(72)` |
| Bash (`nvm.sh`) | 148,844 | 2.192 | **4.968** | 35.476 | 5.066 | **28.57** | 4.00 | **7.14×** | `exact` | `none` |

### 4. Single-Process Peak RSS (`VmHWM`, KiB ↓)

| Language | `yolowsyntax` (KiB ↓) | C `tree-sitter` (KiB ↓) |
|---|---:|---:|
| C | 8,580 | **6,056** |
| Go | 7,416 | **6,404** |
| Java | 7,408 | **6,036** |
| Python | 9,008 | **7,784** |
| JavaScript | 7,832 | **6,724** |
| TypeScript | 8,164 | **7,436** |
| Rust | 9,848 | **7,476** |
| Bash | 10,412 | **9,104** |

*Note*: Both runs execute inside the `yolowsyntax-compare` binary (which links all 41 Zstd-compressed `.pslg.z` tables plus the 8 C grammar crates). The ~0.7–2.5 MiB difference reflects `yolowsyntax` lazily decompressing its `.pslg.z` table and building an owned heap `Language` (plus up to 768 KiB dense state LUT) on first use (`OnceLock`), whereas the C grammar crates place their parse tables directly in static `.rodata`.

### 5. All 41 Languages (`all-corpus`, `all-bench 64 15`, `run_rss.py --all`)

All **5,875 / 5,875 (100.00%)** active corpus test cases pass across all 41 grammars (`22` `:language(...)` skips: `typescript` 1, `tsx` 1, `php` 2, `ocaml` 18). For the 9 markup/config grammars without symbol rules (`css`, `html`, `svelte`, `nix`, `dockerfile`, `make`, `scheme`, `hcl`, `vue`), `outline()` short-circuits in O(1) before parsing (`0.000–0.001 ms`), while `api::parse()` parses the full syntax tree.

| Language | Corpus Pass | Skipped | Cold Load (ms ↓) | `parse` (ms ↓) | `outline` (ms ↓) | Throughput (MB/s ↑) | `has_error` | `outline` | Peak RSS (KiB ↓) |
|---|---:|---:|---:|---:|---:|---:|---|---|---:|
| `c` | 85 / 85 (100.00%) | 0 | 1.919 | 4.178 | 4.636 | 14.98 | `false` | `some(361)` | 8,564 |
| `cpp` | 198 / 198 (100.00%) | 0 | 8.566 | 5.254 | 5.798 | 11.95 | `false` | `some(466)` | 15,820 |
| `csharp` | 179 / 179 (100.00%) | 0 | 4.935 | 6.780 | 7.260 | 9.23 | `true` | `some(473)` | 12,576 |
| `go` | 67 / 67 (100.00%) | 0 | 0.475 | 3.773 | 4.189 | 16.59 | `true` | `some(724)` | 7,476 |
| `java` | 108 / 108 (100.00%) | 0 | 0.710 | 2.799 | 3.225 | 22.35 | `false` | `some(615)` | 7,368 |
| `javascript` | 116 / 116 (100.00%) | 0 | 0.612 | 4.527 | 4.919 | 13.83 | `true` | `some(253)` | 7,808 |
| `typescript` | 111 / 111 (100.00%) | 1 | 1.484 | 4.264 | 4.874 | 14.67 | `true` | `some(902)` | 8,300 |
| `tsx` | 111 / 111 (100.00%) | 1 | 1.843 | 4.207 | 4.834 | 14.87 | `true` | `some(902)` | 8,260 |
| `php` | 146 / 146 (100.00%) | 2 | 1.190 | 8.366 | 8.797 | 7.48 | `true` | `some(314)` | 9,404 |
| `python` | 117 / 117 (100.00%) | 0 | 0.828 | 4.754 | 5.123 | 13.18 | `true` | `some(255)` | 8,968 |
| `rust` | 151 / 151 (100.00%) | 0 | 1.664 | 4.309 | 4.780 | 14.51 | `true` | `some(722)` | 9,720 |
| `lua` | 37 / 37 (100.00%) | 0 | 0.134 | 0.253 | 0.253 | 248.02 | `true` | `none` | 4,104 |
| `bash` | 100 / 100 (100.00%) | 0 | 2.205 | 8.472 | 8.576 | 7.43 | `true` | `some(2)` | 10,420 |
| `ruby` | 291 / 291 (100.00%) | 0 | 1.940 | 0.304 | 0.381 | 205.67 | `false` | `some(76)` | 7,212 |
| `kotlin` | 1413 / 1413 (100.00%) | 0 | 12.193 | 8.875 | 9.508 | 7.12 | `true` | `some(793)` | 21,624 |
| `css` | 40 / 40 (100.00%) | 0 | 0.276 | 2.312 | 0.000 | 27.03 | `false` | `none` | 6,468 |
| `html` | 20 / 20 (100.00%) | 0 | 0.074 | 3.642 | 0.000 | 17.17 | `false` | `none` | 6,096 |
| `objc` | 75 / 75 (100.00%) | 0 | 4.508 | 3.903 | 4.154 | 16.02 | `false` | `some(257)` | 11,600 |
| `dart` | 205 / 205 (100.00%) | 0 | 1.293 | 14.286 | 14.271 | 4.38 | `true` | `none` | 12,756 |
| `julia` | 63 / 63 (100.00%) | 0 | 4.070 | 5.658 | 6.257 | 11.07 | `false` | `some(480)` | 13,760 |
| `nix` | 54 / 54 (100.00%) | 0 | 0.206 | 3.876 | 0.000 | 16.13 | `true` | `none` | 6,192 |
| `dockerfile` | 113 / 113 (100.00%) | 0 | 0.178 | 2.777 | 0.000 | 22.53 | `true` | `none` | 6,096 |
| `ocaml` | 86 / 86 (100.00%) | 18 | 5.576 | 2.917 | 2.923 | 21.43 | `true` | `none` | 13,288 |
| `elixir` | 293 / 293 (100.00%) | 0 | 4.496 | 8.553 | 9.234 | 7.31 | `true` | `some(138)` | 14,376 |
| `r` | 89 / 89 (100.00%) | 0 | 0.824 | 20.609 | 20.842 | 3.05 | `true` | `none` | 11,252 |
| `svelte` | 45 / 45 (100.00%) | 0 | 0.120 | 23.012 | 0.001 | 2.72 | `false` | `none` | 12,012 |
| `solidity` | 126 / 126 (100.00%) | 0 | 0.833 | 2.035 | 2.526 | 30.76 | `false` | `some(1216)` | 6,900 |
| `groovy` | 87 / 87 (100.00%) | 0 | 0.975 | 5.469 | 5.817 | 11.44 | `true` | `some(234)` | 10,576 |
| `make` | 117 / 117 (100.00%) | 0 | 0.392 | 2.053 | 0.000 | 30.51 | `false` | `none` | 6,372 |
| `scheme` | 41 / 41 (100.00%) | 0 | 0.268 | 3.700 | 0.000 | 16.90 | `true` | `none` | 7,104 |
| `commonlisp` | 42 / 42 (100.00%) | 0 | 1.391 | 3.017 | 3.281 | 20.73 | `false` | `some(70)` | 8,896 |
| `pascal` | 88 / 88 (100.00%) | 0 | 1.101 | 3.494 | 3.489 | 18.01 | `true` | `none` | 8,528 |
| `gleam` | 79 / 79 (100.00%) | 0 | 0.724 | 5.130 | 5.461 | 12.20 | `false` | `some(492)` | 7,704 |
| `powershell` | 165 / 165 (100.00%) | 0 | 1.635 | 3.750 | 3.966 | 16.69 | `false` | `some(234)` | 9,688 |
| `cmake` | 68 / 68 (100.00%) | 0 | 0.169 | 4.517 | 4.789 | 13.84 | `false` | `some(130)` | 7,924 |
| `erlang` | 230 / 230 (100.00%) | 0 | 0.604 | 13.743 | 13.820 | 4.55 | `true` | `none` | 12,520 |
| `hcl` | 102 / 102 (100.00%) | 0 | 0.461 | 3.587 | 0.000 | 17.89 | `true` | `none` | 8,168 |
| `vue` | 10 / 10 (100.00%) | 0 | 0.077 | 1.808 | 0.000 | 34.59 | `true` | `none` | 5,636 |
| `d` | 218 / 218 (100.00%) | 0 | 3.799 | 0.274 | 0.306 | 228.38 | `false` | `some(18)` | 9,944 |
| `elm` | 119 / 119 (100.00%) | 0 | 0.578 | 0.887 | 0.892 | 70.69 | `true` | `none` | 5,128 |
| `verilog` | 70 / 70 (100.00%) | 0 | 6.833 | 6.042 | 6.703 | 10.35 | `false` | `some(860)` | 14,104 |
| **Total (41 langs)** | **5,875 / 5,875 (100.00%)** | **22** | **0.074–12.193** | **0.253–23.012** | **0.000–20.842** | **2.72–248.02** | — | — | **4,104–21,624** |
