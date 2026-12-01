# Changelog

## 0.2.1 - 2026-12-01

- **Public-API memory soundness & hard index guards (`src/tree.rs`, `src/stack.rs`, `src/parser.rs`, `src/hw.rs`)**:
  - Remove all unchecked indexing (`get_unchecked` / `get_unchecked_mut`) from public `Arena` and `Stack` accessors so arbitrary safe callers can never trigger UB; restrict unchecked fast-path helpers to `pub(crate) unsafe fn` invoked solely inside `Parser::run` after an O(1) initial-invariant check (`trusted`).
  - Upgrade `hw::decode_le_u16_vec` / `decode_le_u32_vec` length checks from `debug_assert_eq!` to checked runtime `assert_eq!` with `checked_mul`, fix `Arena::new_node` visible-descendant overflow (`saturating_add`), add `saturating_add` guard in `Lexer::run_impl`, and enforce hard arena/cold/stack index caps in `Parser::over_budget` for 26-bit/31-bit packed indices.
- **External scanner synchronization fixes (`src/scanner/r.rs`, `src/parser.rs`)**:
  - Fix `R::pop` to verify the expected scope before popping, preserving `clean_on_false()` and eliminating parse-tree corruption on mismatched R brackets during error recovery.
  - Invalidate `scanner_synced_ext` when a stateful scanner overflows or truncates its serialization buffer (e.g., Bash `> 1024 B` heredoc delimiters) or returns an out-of-range external token index.
- **Grammar table validation & GLR parity hardening (`src/table.rs`, `src/accel.rs`, `src/parser.rs`)**:
  - Fix `Language::for_each_token_actions` slice panic on valid `token_count == 0` tables, reject `symbol_count + alias_count > SYM_ERROR_REPEAT` (preventing sentinel collisions) and `lex.state_count() > u16::MAX` (preventing state wraparound), and widen `build_lex_accel` self-loop comparison.
  - Truncate `Arena::vc_cache` on GLR `select_children` rollback, align `run_single_lr1_impl` GLR handoff (`last_position` / `node_count_at_last_error` / `is_active(0)`), and check cooperative wall-clock timeout immediately after `condense_stack`.
- **Cross-architecture SIMD & portability (`src/hw.rs`, `tests/safety.rs`, `src/bin/ts-convert.rs`)**:
  - Add baseline x86-64 SSE2 16B SIMD for `find_line_starts`, `rposition_newline`, and `find_byte`, plus AArch64 NEON 16B SIMD for `rposition_newline`.
  - Query OS page size dynamically via `getpagesize()` in Linux `PROT_NONE` guard-page tests (supporting 4K/16K/64K kernels) and test SSSE3/SSE2 kernels directly; fix rustdoc link warning in `src/bin/ts-convert.rs`.

- **Benchmarks & release status (`README.md`, `docs/README.zh-CN.md`, `benchmarks/README.md`)**:
  - Yank `0.2.0` on crates.io (superseded by `0.2.1`) and re-run the full 25-round `0.2.1` benchmark and 41-language RSS suite (`2.73×–5.25×` on ~64 KiB corpus inputs, `2.55×–7.27×` on real OSS files, `3,744–21,656 KiB` peak RSS, **5,875 / 5,875 (100.00%)** active corpus pass rate), restoring the ~64 KiB Bash parity column to `both_err_diff` / `none` after fixing the `0.2.0` Bash serialization-overflow sync bug.

## 0.2.0 - 2026-12-01 (yanked — superseded by 0.2.1)

- **Lift `#![forbid(unsafe_code)]` to `#![deny(unsafe_op_in_unsafe_fn)]` & hardware-adaptive SIMD dispatch (`src/hw.rs`)**: Add runtime-dispatched x86-64 AVX2/SSSE3/SSE2 and AArch64 NEON kernels with bit-identical portable scalar fallbacks, documented `// SAFETY:` invariants on every `unsafe` block, and Linux `PROT_NONE` MMU guard-page zero-overread tests across `0..=257` byte boundaries.
- **Upgrade [`yolowzstd`](https://crates.io/crates/yolowzstd) to `0.3.1` & recompress all 41 grammar tables**: Recompress all 41 `tables/*.pslg.z` with `yolowzstd 0.3.1` entropy-guided optimal parsing (level 22 + XXH64 checksum), cutting table size by **30.85%** (`6,517,141` -> `4,506,482` bytes / `4.30 MiB`; `.crate` archive `6.28 MiB` -> `3.95 MiB`) with 100% byte-for-byte raw `.pslg` identity.
- **Formal automata & hardware-coupled lexer overhaul (`src/accel.rs`, `src/lexer.rs`)**:
  - Moore-factored `LexAccel` with Mealy fused pure-accepting sink opcode (`kind == 3`, `ADVANCE_AND_ACCEPT_SINK`), zero-copy row deduplication (Tarjan & Yao, CACM 1979), Myhill–Nerode ASCII column equivalence compression (Hopcroft 1971 / Dragon Book §3.9.8), and O(segs) `u128` self-loop bitmask extraction.
  - 2-nibble `vpshufb` / `vqtbl1q_u8` 32B/16B SIMD self-loop scanning (Langdale & Lemire, VLDB 2019) with geometric run-length scalar peeling.
  - Formal DFS-compiled `KeywordTable` open-addressed hash table (handling state-0 `SKIP` sets cleanly across languages) replacing per-identifier keyword DFA execution.
- **Elkhound hybrid LR(1)/GLR engine & cache-line memory layout (`src/parser.rs`, `src/stack.rs`, `src/tree.rs`, `src/table.rs`)**:
  - Elkhound deterministic single-version LR(1) fast path (McPeak & Necula, CC 2004) with `linear_base` in-place `SNode` pop/reuse, whole-loop AVX2 specialization (`run_single_lr1_avx2`, eliminating per-token `vzeroupper` transitions), and batched timeout ticks.
  - Pack `Node` from `56 B` -> **`32 B`** (exact half-cache-line) via `ColdNode` hot/cold splitting and inline 8-bit `ext_u8` (`0..=253` inline, `254` cold overflow), pack `Link` from `12 B` -> **`8 B`**, and memoize `count_visible_children` (`vc_cache`) to eliminate O(N²) during error recovery.
  - Zero-copy streaming `Language::from_bytes_runtime` (eliminating temporary `entries`/`state_start` `Vec<u32>` peak allocations), expanded O(1) dense state coverage (up to `768 KiB`), SoA 16-sentinel-padded `SparseEntries` with 16-wide AVX2 / 8-wide SSE2 & NEON search (Schlegel et al., DaMoN 2009), and 64-bit inline `FastAction` encoding.
- **External scanners & zero-intermediate direct-arena `outline()` (`src/scanner/`, `src/extract.rs`)**:
  - Replace dynamic `Box<dyn Scanner>` dispatch with concrete `AnyScanner` enum, cached-lookahead `ScanLexer`, 2-cycle bitmask `is_space`/`is_alpha`, `is_stateless()`/`clean_on_false()` state-sync elision, zero-alloc compile-time tag lookup in `html.rs`, and SIMD newline scans in `rust.rs`.
  - Rewrite `extract.rs` to walk `Arena` directly without allocating an intermediate `Nodes` tree or descending into function bodies, add O(1) `cost() == 0` error pruning, SIMD `find_line_starts`/`find_byte`, and O(1) `Lang::has_outline_rules()` short-circuit for the 9 non-symbol grammars.
- **Verified parity, speed, and memory**:
  - Official corpus parity remains **5,875 / 5,875 (100.00%)** across all 41 languages (`0` failed, `22` `:language(...)` skips).
  - Speedups vs C `tree-sitter 0.26.13` reach **2.80×–5.46×** on ~64 KiB corpus inputs (up from `1.95×–4.02×`) and **2.71×–7.54×** on standalone real OSS files (up from `2.05×–5.22×`), with post-parse `outline()` overhead reduced to ~`0.0–0.5 ms` and 41-language peak RSS reduced to **`4,104–21,624 KiB`** (down from `3,700–24,948 KiB`; `-2.3 to -4.5 MiB` on `typescript`, `bash`, `cpp`, `csharp`, `kotlin`, `verilog`). (See `0.2.1` for the refreshed post-fix benchmark suite.)

## 0.1.2 - 2026-11-13

- Wire `Limits.max_versions` into `Parser::reduce` and GLR recovery (default `6`, retaining `MAX_VERSION_COUNT_OVERFLOW = 4`), check oversized inputs and zero budgets before preallocation via `Parser::try_new`, cap initial `Arena` reserve capacity (`32,768` nodes), enforce `kids` arena budget, and drop oversized parser state when returning a tiny `truncated` degraded tree.
- Add batched cooperative wall-clock deadline checks (`Limits.max_millis`, default `0` = disabled) across `Lexer::run`, external scanners (`ScanLexer`), error recovery, and pre-compaction checks, plus incremental `Lexer::column` caching to avoid O(N²) scans on long single lines.
- Harden grammar table deserialization (`Language::from_bytes` / `validate`) against truncated payloads, oversized string count preallocations, out-of-range states/symbols/aliases/fields/lex modes/scanner maps, and non-monotonic lexer states; fix `DenseTable` + `Language::to_bytes()` roundtrip fidelity so runtime tables serialize cleanly without losing stripped prefix entries.
- Fix `compact::maybe_compact` to run `compact_stack()` before `compact_arena()` when dead GLR stack heads would otherwise pin unreachable AST nodes.
- Add `tests/safety.rs` regression tests and upgrade `benchmarks/compare` + `benchmarks/fetch_corpus.py` to assert parse parity, verify lossless `outline()` reconstruction vs `None`, and measure standalone real OSS files (`real-bench`).
- Clarify scope, `Limits` cooperative semantics, `outline()` rules (32 symbol languages vs 9 tree-only languages), corpus skip counts (`22` `:language(...)` skips across `5,897` cases), and MIT / Apache-2.0 attributions across README and `THIRD-PARTY.md`.

## 0.1.1 - 2026-11-13

- Replace `miniz_oxide` with pure-Rust [`yolowzstd`](https://crates.io/crates/yolowzstd) (`0.1.2`, `#![forbid(unsafe_code)]`) and recompress all 41 `.pslg.z` tables with Zstd level 19 (`6.52 MB` / `6.2 MiB` on disk, down 29.4% from `9.23 MB` zlib).
- Speed up cold load, lexing, and GLR parsing: add O(1) `LexAscii` fast path, O(1) `DenseTable` state lookup (stripping redundant `entries` prefixes via `from_bytes_runtime`), 8-byte packed `Seg`, inline `SNode` links + pooled `extra_links`, zero-alloc `Parser::reduce` fast path, and batched little-endian decoding.
- Fix `recover::do_all_potential_reductions` when `lookahead_symbol == 0` under `DenseTable` via `Language::for_each_token_actions`, bringing official corpus pass rate to **5,875 / 5,875 (100.00%)** across all 41 languages.
- Benchmark speedups on 64 KiB inputs vs C `tree-sitter 0.26.13` reach **1.94×–4.10×** across all 8 benchmarked languages (up from `0.83×–1.75×` in `0.1.0`), with `8–11 MiB` (`9,256–11,412 KiB`) peak RSS.
- Expand benchmark harness (`fetch_corpus.py`, `yolowsyntax-compare`, `run_rss.py`) to cover all 41 languages (`all-corpus`, `all-bench`, `run_rss.py --all`).

## 0.1.0 - 2026-11-13

- Initial standalone release extracted from PageSift (`pagesift-syntax`).
- Pure-Rust (`#![forbid(unsafe_code)]`) tree-sitter-compatible runtime with bounded GLR stack depth, version count, node count, step budget, and wall-clock timeout (`Limits`).
- Embedded zlib-compressed parse tables (`tables/*.pslg.z`) and external scanners for 41 languages, lazily decompressed per language via `OnceLock`.
- Structural code outline extraction (`outline`) producing top-level `sections`, `symbols` (functions, methods, structs, classes, enums, traits, interfaces, types), and `imports`.
- Optional `tools` feature providing `ts-convert`, `ts-corpus`, and `ts-parse` CLI binaries.
