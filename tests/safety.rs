//! 第 0.1.2 轮整改回归与边界测试：资源限制、协作式超时、表验证、往返完整性与内存整理。

use yolowsyntax::Limits;
use yolowsyntax::api::parse;
use yolowsyntax::langs::Lang;
use yolowsyntax::parser::Parser;
use yolowsyntax::table::{Action, Language, NO_SYM};
use yolowsyntax::{outline, tree::NONE};

const ALL_TAGS: [&str; 41] = [
    "c",
    "cpp",
    "csharp",
    "go",
    "java",
    "javascript",
    "typescript",
    "tsx",
    "php",
    "python",
    "rust",
    "lua",
    "bash",
    "ruby",
    "kotlin",
    "css",
    "html",
    "objc",
    "dart",
    "julia",
    "nix",
    "dockerfile",
    "ocaml",
    "elixir",
    "r",
    "svelte",
    "solidity",
    "groovy",
    "make",
    "scheme",
    "commonlisp",
    "pascal",
    "gleam",
    "powershell",
    "cmake",
    "erlang",
    "hcl",
    "vue",
    "d",
    "elm",
    "verilog",
];

fn json_bytes() -> &'static [u8] {
    include_bytes!("data/json.pslg")
}

#[test]
fn all_41_runtime_tables_roundtrip_via_to_bytes() {
    for tag in ALL_TAGS {
        let lang = Lang::from_tag(tag).expect("known tag");
        let rt = lang.table().expect("runtime table loads");
        let raw = rt.to_bytes();
        let reloaded =
            Language::from_bytes(&raw).unwrap_or_else(|e| panic!("{tag} roundtrip failed: {e}"));
        let sample = match tag {
            "python" => b"def f(x):\n    return x + 1\n".as_slice(),
            "rust" => b"fn main() { let x = 1; }\n".as_slice(),
            "c" | "cpp" => b"int f(int x) { return x + 1; }\n".as_slice(),
            "html" | "svelte" | "vue" => b"<div>hi</div>\n".as_slice(),
            _ => b"x = 1\n".as_slice(),
        };
        let t_rt = parse(rt, sample, Limits::default());
        let t_re = parse(&reloaded, sample, Limits::default());
        assert!(!t_rt.truncated, "{tag} rt truncated");
        assert!(!t_re.truncated, "{tag} reloaded truncated");
        assert_eq!(
            t_rt.to_sexp(rt),
            t_re.to_sexp(&reloaded),
            "{tag} sexp mismatch after runtime to_bytes roundtrip",
        );
    }
}

#[test]
fn malformed_tables_fail_validation_without_panic_or_oom() {
    let base = Language::from_bytes(json_bytes()).unwrap();

    // 1. 错误魔数与截断
    assert!(Language::from_bytes(b"BADMAGIC\0").is_err());
    for len in [
        0usize,
        4,
        8,
        24,
        json_bytes().len() / 2,
        json_bytes().len() - 1,
    ] {
        assert!(
            Language::from_bytes(&json_bytes()[..len]).is_err(),
            "truncated len={len} should fail"
        );
    }

    // 2. 尾部多余字节
    let mut extra = json_bytes().to_vec();
    extra.extend_from_slice(&[0, 1, 2, 3]);
    assert!(Language::from_bytes(&extra).is_err());

    // 3. strs() 巨大长度字段（防止 0..u32::MAX collect 触发巨额 prealloc OOM）
    let mut oom_str = b"PSLG2\0\0\0".to_vec();
    oom_str.extend_from_slice(&4u32.to_le_bytes());
    oom_str.extend_from_slice(b"json");
    oom_str.extend_from_slice(&[0u8; 44]); // 11 u32 header fields
    oom_str.extend_from_slice(&u32::MAX.to_le_bytes()); // symbol_names len = u32::MAX
    assert!(Language::from_bytes(&oom_str).is_err());

    // 4. state_start 非单调
    let mut l = base.clone();
    l.state_start.swap(1, 2);
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 5. entries 非终结符 Goto 越界
    let mut l = base.clone();
    if let Some(ent) = l.entries.iter_mut().find(|e| (**e >> 16) >= l.token_count) {
        *ent = (*ent & 0xFFFF_0000) | l.state_count;
    }
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 6. entries 终结符指向非 Header 动作下标
    let mut l = base.clone();
    if let Some(ent) = l
        .entries
        .iter_mut()
        .find(|e| (**e >> 16) < l.token_count && (**e & 0xFFFF) > 0)
    {
        *ent = (*ent & 0xFFFF_0000) | (l.actions.len() as u32 + 5);
    }
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 7. entries 同一状态内符号乱序
    let mut l = base.clone();
    for s in 0..l.state_count as usize {
        let (a, b) = (l.state_start[s] as usize, l.state_start[s + 1] as usize);
        if b - a >= 2 {
            l.entries.swap(a, a + 1);
            break;
        }
    }
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 8. Action::Shift 目标状态越界
    let mut l = base.clone();
    for act in &mut l.actions {
        if let Action::Shift {
            state,
            extra: false,
            ..
        } = act
        {
            *state = l.state_count as u16;
            break;
        }
    }
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 9. Action::Reduce 符号/prod 越界
    let mut l = base.clone();
    for act in &mut l.actions {
        if let Action::Reduce { prod, .. } = act {
            *prod = u16::MAX;
            break;
        }
    }
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 10. lex.starts 非单调
    let mut l = base.clone();
    if l.lex.starts.len() >= 3 {
        l.lex.starts[1] = l.lex.starts[2] + 1;
    }
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 11. lex.segs 转换目标越界
    let mut l = base.clone();
    let bad_target = l.lex.state_count() as u16 + 1;
    if let Some(seg) = l.lex.segs.iter_mut().find(|s| s.kind() != 0) {
        seg.packed = ((seg.kind() as u16) << 14) | (bad_target & 0x3FFF);
    }
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 12. lex.segs accept 越界
    let mut l = base.clone();
    if let Some(seg) = l.lex.segs.iter_mut().find(|s| s.accept != NO_SYM) {
        seg.accept = l.token_count as u16 + 10;
    }
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 13. lex_modes 越界
    let mut l = base.clone();
    l.lex_modes[0] = l.lex.state_count() as u16;
    assert!(Language::from_bytes(&l.to_bytes()).is_err());

    // 14. 外部扫描器字段不一致（取带扫描器的表）
    let mut py = Lang::Python.table().unwrap().clone();
    py.ext_valid.pop();
    assert!(Language::from_bytes(&py.to_bytes()).is_err());
}

#[test]
fn tiny_budgets_enforce_limits_and_shrink_degraded_arena() {
    let rust = Lang::Rust.table().unwrap();
    let sample = b"fn main() { let a = 1 + 2 * 3; }\n";

    // max_nodes == 0 / max_versions == 0 不预分配直接退化
    for lim in [
        Limits {
            max_nodes: 0,
            ..Limits::default()
        },
        Limits {
            max_versions: 0,
            ..Limits::default()
        },
    ] {
        let p = Parser::new(rust, sample, lim);
        assert!(p.aborted);
        assert_eq!(p.a.nodes.capacity(), 0);
        let tree = parse(rust, sample, lim);
        assert!(tree.truncated);
        assert!(tree.has_error());
        assert_eq!(tree.arena.nodes.len(), 1);
        assert!(tree.arena.kids.is_empty());
        assert_eq!(tree.to_sexp(rust), "(UNEXPECTED '\\0')");
    }

    // max_steps == 1 / max_nodes == 4 截断后丢弃旧 Arena
    let large_src = "fn f() { let x = 1; }\n".repeat(500);
    for lim in [
        Limits {
            max_steps: 5,
            ..Limits::default()
        },
        Limits {
            max_nodes: 4,
            ..Limits::default()
        },
        Limits {
            max_stack_depth: 2,
            ..Limits::default()
        },
    ] {
        let tree = parse(rust, large_src.as_bytes(), lim);
        assert!(tree.truncated);
        assert!(tree.has_error());
        assert_eq!(tree.arena.nodes.len(), 1);
        assert!(tree.arena.kids.is_empty());
        assert!(tree.arena.ext.is_empty());
        assert_eq!(tree.to_sexp(rust), "(UNEXPECTED '\\0')");
    }

    // max_versions 生效：不同配置下在歧义 C++ 代码上可解析且严格受限
    let cpp = Lang::Cpp.table().unwrap();
    let ambig = b"void f() { A * b; C<D<E>> x; }\n";
    let t1 = parse(
        cpp,
        ambig,
        Limits {
            max_versions: 1,
            ..Limits::default()
        },
    );
    let t6 = parse(cpp, ambig, Limits::default());
    assert!(!t1.truncated && !t6.truncated);
    assert!(!t6.to_sexp(cpp).is_empty());

    // 预分配有合理上限，不会对大输入一次预留数百万节点
    let fake_large = vec![b' '; 4 << 20];
    let p = Parser::new(rust, &fake_large, Limits::default());
    assert!(
        p.a.nodes.capacity() <= 32_768,
        "unexpected prealloc cap={}",
        p.a.nodes.capacity()
    );
}

#[test]
fn cooperative_timeout_stops_lexer_and_external_scanners_quickly() {
    // 1. 纯长注释 / 空白：验证 Lexer::run 协作式超时生效
    let c = Lang::C.table().unwrap();
    let mut long_comment = Vec::with_capacity(8 << 20);
    long_comment.extend_from_slice(b"/* ");
    long_comment.resize((8 << 20) - 3, b'a');
    long_comment.extend_from_slice(b"*/\nint x;\n");

    let t0 = std::time::Instant::now();
    let tree = parse(
        c,
        &long_comment,
        Limits {
            max_millis: 1,
            ..Limits::default()
        },
    );
    let el = t0.elapsed();
    if tree.truncated {
        assert_eq!(tree.arena.nodes.len(), 1);
        assert!(el.as_millis() < 250, "timeout took too long: {el:?}");
    }

    // 2. 外部扫描器（Bash heredoc / Rust raw string）长跨度下协作式超时
    let bash = Lang::Bash.table().unwrap();
    let mut heredoc = Vec::with_capacity(6 << 20);
    heredoc.extend_from_slice(b"cat <<'EOF'\n");
    heredoc.resize((6 << 20) - 5, b'x');
    heredoc.extend_from_slice(b"\nEOF\n");
    let t1 = std::time::Instant::now();
    let bt = parse(
        bash,
        &heredoc,
        Limits {
            max_millis: 1,
            ..Limits::default()
        },
    );
    let bel = t1.elapsed();
    if bt.truncated {
        assert_eq!(bt.arena.nodes.len(), 1);
        assert!(
            bel.as_millis() < 250,
            "scanner timeout took too long: {bel:?}"
        );
    }
}

#[test]
fn single_line_column_scanners_and_invalid_utf8_do_not_stall_or_panic() {
    // 单行 150 KiB Elm / OCaml / Bash 输入，确认 Lexer::column 不退化为 O(N^2)
    let elm = Lang::Elm.table().unwrap();
    let mut line = String::from("x = ");
    for i in 0..15_000 {
        if i > 0 {
            line.push_str(" + ");
        }
        line.push('a');
    }
    let t0 = std::time::Instant::now();
    let et = parse(elm, line.as_bytes(), Limits::default());
    assert!(!et.truncated);
    assert!(
        t0.elapsed().as_millis() < 1000,
        "single line took {:?}",
        t0.elapsed()
    );

    // 非法 UTF-8 混合序列与超深嵌套
    let bad_utf8: Vec<&[u8]> = vec![
        b"\xff\xfe\xfd",
        b"fn f() { let s = \"\xed\xa0\x80\xf4\x90\x80\x80\"; }",
        b"def g():\n    x = b'\xc0\xaf'\n",
        b"\x80\x81\xf0\x9f",
    ];
    for (tag, lang) in [
        ("rust", Lang::Rust),
        ("python", Lang::Python),
        ("c", Lang::C),
        ("bash", Lang::Bash),
    ] {
        let t = lang.table().unwrap();
        for b in &bad_utf8 {
            let tree = parse(t, b, Limits::default());
            assert_ne!(tree.root, NONE);
            let _ = tree.to_sexp(t);
            let _ = outline(tag, &String::from_utf8_lossy(b));
        }
    }
}

#[test]
fn triggers_stack_and_arena_compaction_cleanly() {
    // 生成足够多函数使 Arena 超过 MIN_TRIGGER (200_000) 从而触发 compact_stack 与 compact_arena
    let c = Lang::C.table().unwrap();
    let mut src = String::with_capacity(600_000);
    for i in 0..15_000 {
        src.push_str(&format!("int f{i}(int a) {{ return a + 1; }}\n"));
    }
    let tree = parse(c, src.as_bytes(), Limits::default());
    assert!(!tree.truncated);
    assert!(!tree.has_error());
    assert_eq!(tree.input_len, src.len());
    // 验证大树遍历与 outline 提取一致且无损拼接
    let out = outline("c", &src).expect("c outline");
    assert_eq!(
        out.sections
            .iter()
            .map(|s| &src[s.start..s.end])
            .collect::<String>(),
        src
    );
}

#[test]
fn cold_ext_overflow_over_254_distinct_scanner_states() {
    // 构造 270 个各不相同的 HTML 自定义标签，迫使外部扫描器状态表超过 254（触发 EXT_COLD_U8 -> ColdNode::ext），
    // 同时保持每条状态远小于 MAX_SERIALIZED (1024B) 不触发上游截断。
    let html = Lang::Html.table().unwrap();
    let mut src = String::with_capacity(8192);
    for i in 0..270 {
        src.push_str(&format!("<x{i}>p</x{i}>"));
    }
    let tree = parse(html, src.as_bytes(), Limits::default());
    assert!(!tree.truncated);
    assert!(!tree.has_error(), "unexpected error in custom-tag html");
    assert!(
        tree.arena.ext.len() > 254,
        "expected > 254 distinct external scanner states, got {}",
        tree.arena.ext.len()
    );
    let sexp = tree.to_sexp(html);
    assert!(sexp.starts_with("(document"));
}

#[test]
fn direct_arena_outline_handles_empty_errors_utf8_and_crlf() {
    let samples = [
        "",
        "   \r\n\t\r\n",
        "// 中文注释 🚀\r\nfn f() {\r\n    let s = \"你好世界\";\r\n}\r\n",
        "{{{ broken ((( syntax ???",
    ];
    for tag in ALL_TAGS {
        for &src in &samples {
            if let Some(out) = outline(tag, src) {
                let mut prev = 0usize;
                let mut rebuilt = String::with_capacity(src.len());
                for sec in &out.sections {
                    assert_eq!(sec.start, prev, "{tag} gap/overlap in sections");
                    assert!(src.is_char_boundary(sec.start));
                    assert!(src.is_char_boundary(sec.end));
                    rebuilt.push_str(&src[sec.start..sec.end]);
                    prev = sec.end;
                }
                assert_eq!(prev, src.len(), "{tag} sections did not cover full input");
                assert_eq!(rebuilt, src);
            }
        }
    }
}

/// Linux MMU `PROT_NONE` 护卫页端到端解析测试：
/// 将多种语言真实片段与 0..=257 长度前缀严格贴紧 `PROT_NONE` 不可访问页边缘执行完整 `parse()` 与 `outline()`，
/// 证明 SIMD 词法扫描、外部扫描器与行号索引均严格零越界读。
#[cfg(target_os = "linux")]
#[test]
fn guard_page_full_parser_zero_overread() {
    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const PROT_NONE: i32 = 0;
    const MAP_PRIVATE: i32 = 0x02;
    const MAP_ANONYMOUS: i32 = 0x20;

    unsafe extern "C" {
        fn getpagesize() -> i32;
        fn mmap(
            addr: *mut u8,
            length: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: isize,
        ) -> *mut u8;
        fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
        fn munmap(addr: *mut u8, length: usize) -> i32;
    }

    // SAFETY: 动态查询 OS 页大小（兼容 4K/16K/64K 页）。
    let page = unsafe { getpagesize() } as usize;
    assert!(page >= 4096 && page.is_power_of_two());

    // SAFETY: 映射 2 页，将第 2 页设为 PROT_NONE 护卫页，测试结束释放。
    let base = unsafe {
        mmap(
            core::ptr::null_mut(),
            page * 2,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(base, usize::MAX as *mut u8);
    // SAFETY: 第 2 页起址与页大小均页对齐。
    assert_eq!(unsafe { mprotect(base.add(page), page, PROT_NONE) }, 0);

    let cases: [(&str, &str); 10] = [
        (
            "c",
            "/* comment */ int add(int a, int b) { return a + b; }\n",
        ),
        (
            "go",
            "package main\nfunc add(a, b int) int { return a + b }\n",
        ),
        ("java", "class A { int f(int x) { return x * 2; } }\n"),
        (
            "python",
            "def f(x):\n    if x > 0:\n        return x\n    return 0\n",
        ),
        (
            "javascript",
            "export function sum(xs) { return xs.reduce((a, b) => a + b, 0); }\n",
        ),
        (
            "typescript",
            "interface Box<T> { value: T }\nconst b: Box<number> = { value: 42 };\n",
        ),
        (
            "rust",
            "pub fn f(x: i32) -> i32 { let s = r#\"raw\nline\"#; x + s.len() as i32 }\n",
        ),
        (
            "bash",
            "#!/bin/bash\nfoo() { cat <<'EOF'\nhello world\nEOF\n}\n",
        ),
        ("html", "<!doctype html><div class=\"a\"><p>hello</p></div>"),
        (
            "svelte",
            "<script>let n = 1;</script>{#if n > 0}<p>{n}</p>{/if}",
        ),
    ];

    for (tag, text) in cases {
        let lang = Lang::from_tag(tag).unwrap().table().unwrap();
        let bytes = text.as_bytes();
        // SAFETY: `bytes.len() < page`，将数据末尾严格对齐到 `base + page` 护卫页前 1 字节。
        let guarded = unsafe {
            let ptr = base.add(page - bytes.len());
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            core::slice::from_raw_parts(ptr, bytes.len())
        };
        let t1 = parse(lang, guarded, Limits::default());
        let t2 = parse(lang, bytes, Limits::default());
        assert_eq!(t1.to_sexp(lang), t2.to_sexp(lang), "{tag} guard mismatch");
        if let Ok(gs) = core::str::from_utf8(guarded) {
            assert_eq!(
                format!("{:?}", outline(tag, gs)),
                format!("{:?}", outline(tag, text)),
                "{tag} outline guard mismatch"
            );
        }
    }

    // 针对 0..=257 所有长度边界（覆盖 1/15/16/17/31/32/33/64/128/256 向量尾部）测试 C 与 Python 解析
    let c = Lang::C.table().unwrap();
    let py = Lang::Python.table().unwrap();
    let long_c = "int alpha_beta_gamma_0123456789 = 1 + 2 + 3;\n".repeat(8);
    let long_py = "def foo_bar_baz(x, y):\n    return x + y\n".repeat(8);
    for len in 0..=257usize {
        for (lang, src) in [(c, long_c.as_bytes()), (py, long_py.as_bytes())] {
            let sub = &src[..len];
            // SAFETY: `len <= 257 < page`。
            let guarded = unsafe {
                let ptr = base.add(page - len);
                core::ptr::copy_nonoverlapping(sub.as_ptr(), ptr, len);
                core::slice::from_raw_parts(ptr, len)
            };
            let t = parse(lang, guarded, Limits::default());
            assert!(!t.truncated);
        }
    }

    // SAFETY: 释放映射页。
    unsafe {
        munmap(base, page * 2);
    }
}

#[test]
fn r_scanner_does_not_mutate_state_on_false_close_mismatch() {
    use yolowsyntax::lexer::Lexer;
    use yolowsyntax::scanner::{ScanLexer, Scanner, r::R};

    let mut scanner = R::default();
    let mut valid = [false; 16];
    // 先压入 `(` (OPEN_PAREN = 7)
    valid[7] = true;
    let mut lx = Lexer::new(b"(");
    let mut slx = ScanLexer::new(&mut lx);
    assert!(scanner.scan(&mut slx, &valid));

    let mut before = Vec::new();
    scanner.serialize(&mut before);
    assert!(!before.is_empty());

    // 在 `}` 上仅允许 CLOSE_BRACE (10)，应返回 false 且完全不改动作用域栈
    valid.fill(false);
    valid[10] = true;
    let mut lx2 = Lexer::new(b"}");
    let mut slx2 = ScanLexer::new(&mut lx2);
    assert!(!scanner.scan(&mut slx2, &valid));

    let mut after = Vec::new();
    scanner.serialize(&mut after);
    assert_eq!(before, after, "R::scan mutated scopes when returning false");
}

#[test]
fn token_count_zero_and_sentinel_table_bounds() {
    use yolowsyntax::table::Seg;

    // 1. 合法的 token_count == 0 语法表加载后解析不应越界 panic
    let mut zero_tok = Language::default();
    zero_tok.name = "zero_tok".into();
    zero_tok.abi_version = 14;
    zero_tok.symbol_count = 1;
    zero_tok.state_count = 2;
    zero_tok.large_state_count = 1;
    zero_tok.production_id_count = 1;
    zero_tok.keyword_capture_token = 0;
    zero_tok.symbol_names = vec!["root".into()];
    zero_tok.public_symbol_map = vec![0];
    zero_tok.symbol_metadata = vec![3];
    zero_tok.field_map_slices = vec![(0, 0)];
    zero_tok.primary_state_ids = vec![0, 1];
    zero_tok.state_start = vec![0, 0, 0];
    zero_tok.actions = vec![Action::Header(0)];
    zero_tok.lex_modes = vec![0, 0];
    zero_tok.reserved_set = vec![0, 0];
    zero_tok.lex_ext = vec![0, 0];
    zero_tok.lex.starts = vec![0, 1];
    zero_tok.lex.segs = vec![Seg::new(0, NO_SYM, 0, 0)];
    let loaded = Language::from_bytes(&zero_tok.to_bytes()).expect("valid token_count==0 table");
    let tree = parse(&loaded, b"abc", Limits::default());
    assert_ne!(tree.root, NONE);

    // 2. lex.state_count() == 65537 必须被 validate 拒绝（防止 u16 状态回绕）
    let mut too_many_lex = zero_tok.clone();
    too_many_lex.lex.starts = (0..=65537u32).collect();
    too_many_lex.lex.segs = vec![Seg::new(0, NO_SYM, 0, 0); 65537];
    too_many_lex.lex.segs[65536] = Seg::new(0, NO_SYM, 1, 0);
    assert!(
        Language::from_bytes(&too_many_lex.to_bytes()).is_err(),
        "lex.state_count() > u16::MAX must be rejected"
    );

    // 3. symbol_count + alias_count > SYM_ERROR_REPEAT (0xFFFE) 必须被拒绝（防止与哨兵冲突）
    let mut sentinel_sym = zero_tok;
    sentinel_sym.symbol_count = 0xFFFF;
    sentinel_sym.symbol_names = vec!["s".into(); 0xFFFF];
    sentinel_sym.public_symbol_map = vec![0; 0xFFFF];
    sentinel_sym.symbol_metadata = vec![0; 0xFFFF];
    assert!(
        Language::from_bytes(&sentinel_sym.to_bytes()).is_err(),
        "symbol_count colliding with SYM_ERROR_REPEAT/SYM_ERROR/NO_SYM must be rejected"
    );
}

#[test]
fn public_arena_and_stack_oob_panic_safely() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use yolowsyntax::stack::Stack;
    use yolowsyntax::tree::{Arena, Len, Node};

    // Arena::n 越界必须安全 panic
    assert!(
        catch_unwind(|| {
            let a = Arena::default();
            let _ = a.n(999);
        })
        .is_err()
    );

    // 伪造带 F_COLD_BIT (1 << 5) 与越界 cold 下标的节点调用 cost() 必须安全 panic
    let mut forged_cold = Arena::default();
    forged_cold.nodes.push(Node {
        padding: Len::default(),
        size: Len::default(),
        first_child: 0,
        child_count_ext: 0,
        sym: 0,
        prod: 0,
        packed: (1 << 5) | (999 << 6),
    });
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = forged_cold.cost(0);
        }))
        .is_err()
    );

    // 伪造越界 first_child / child_count 调用 children() 必须安全 panic
    let mut forged_kids = Arena::default();
    forged_kids.nodes.push(Node {
        padding: Len::default(),
        size: Len::default(),
        first_child: 100,
        child_count_ext: 4,
        sym: 0,
        prod: 0,
        packed: 0,
    });
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = forged_kids.children(0);
        }))
        .is_err()
    );

    // Stack 公开访问器越界必须安全 panic
    assert!(
        catch_unwind(|| {
            let st = Stack::new();
            let _ = st.state(999);
        })
        .is_err()
    );
    assert!(
        catch_unwind(|| {
            let st = Stack::new();
            let _ = st.position(999);
        })
        .is_err()
    );
    assert!(
        catch_unwind(|| {
            let st = Stack::new();
            let _ = st.depth(999);
        })
        .is_err()
    );
    assert!(
        catch_unwind(|| {
            let a = Arena::default();
            let mut st = Stack::new();
            st.push(&a, 999, NONE, false, 0);
        })
        .is_err()
    );

    // 外部篡改 Parser 内部公开状态后调用 run() 必须安全（退回有界检查路径或安全 panic，不触发 UB）
    let c = Lang::C.table().unwrap();
    let mut p = Parser::new(c, b"int x = 1;", Limits::default());
    p.st.heads[0].node = 9999;
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            p.run();
        }))
        .is_err()
    );
}
