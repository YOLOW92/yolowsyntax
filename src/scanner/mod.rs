//! 外部扫描器：官方语法里手写的 `scanner.c` 用 Rust 重写（具体枚举分发 + 缓存前瞻 `ScanLexer`）。
//!
//! 约定与官方相同：`scan` 按 `valid` 判断哪些外部记号此刻可用，成功时用 `set_result` 给出外部记号序号；
//! 状态通过 `serialize`/`deserialize` 随记号保存，解析器回退或分叉后会把状态恢复到最后一个外部记号之后。

use crate::hw;
use crate::lexer::{Lexer, decode_at};

pub mod bash;
pub mod cmake;
pub mod cpp;
pub mod csharp;
pub mod css;
pub mod d;
pub mod dart;
pub mod dockerfile;
pub mod elixir;
pub mod elm;
pub mod erlang;
pub mod gleam;
pub mod hcl;
pub mod html;
pub mod js;
pub mod julia;
pub mod kotlin;
pub mod lua;
pub mod nix;
pub mod ocaml;
pub mod php;
pub mod powershell;
pub mod python;
pub mod r;
pub mod ruby;
pub mod rust;
pub mod svelte;
pub mod toml;
pub mod ts;
pub mod vue;

/// 序列化缓冲上限（与官方 `TREE_SITTER_SERIALIZATION_BUFFER_SIZE` 相同）。
pub const MAX_SERIALIZED: usize = 1024;

pub trait Scanner {
    fn scan(&mut self, lx: &mut ScanLexer, valid: &[bool]) -> bool;
    fn serialize(&self, out: &mut Vec<u8>);
    /// 空切片表示回到初始状态。
    fn deserialize(&mut self, data: &[u8]);
}

/// 零虚表开销的闭集扫描器枚举（供 `Parser` 内联分发，跳过无状态/干净扫描器的冗余序列化与反序列化）。
#[allow(clippy::large_enum_variant)]
pub(crate) enum AnyScanner {
    Bash(bash::Bash),
    Ruby(ruby::Ruby),
    Kotlin(kotlin::Kotlin),
    Css(css::Css),
    Elm(elm::Elm),
    D(d::D),
    Hcl(hcl::Hcl),
    CMake(cmake::CMake),
    Erlang(erlang::Erlang),
    Gleam(gleam::Gleam),
    PowerShell(powershell::PowerShell),
    R(r::R),
    Elixir(elixir::Elixir),
    Ocaml(ocaml::Ocaml),
    Dockerfile(dockerfile::Dockerfile),
    Nix(nix::Nix),
    Julia(julia::Julia),
    Dart(dart::Dart),
    Html(html::Html),
    Python(python::Python),
    Cpp(cpp::Cpp),
    Lua(lua::Lua),
    Toml(toml::Toml),
    Php(php::Php),
    CSharp(csharp::CSharp),
    Rust(rust::Rust),
    Js(js::Js),
    Ts(ts::Ts),
}

impl AnyScanner {
    #[inline(always)]
    pub(crate) fn is_stateless(&self) -> bool {
        matches!(
            self,
            AnyScanner::Js(_)
                | AnyScanner::Ts(_)
                | AnyScanner::Css(_)
                | AnyScanner::D(_)
                | AnyScanner::Erlang(_)
                | AnyScanner::Gleam(_)
                | AnyScanner::PowerShell(_)
                | AnyScanner::Elixir(_)
                | AnyScanner::Nix(_)
                | AnyScanner::Julia(_)
                | AnyScanner::Dart(_)
                | AnyScanner::Toml(_)
        )
    }

    /// 经审计确认 `scan()` 返回 `false` 时未修改内部状态的扫描器，可跳过重复 `deserialize`。
    #[inline(always)]
    pub(crate) fn clean_on_false(&self) -> bool {
        match self {
            AnyScanner::Python(_)
            | AnyScanner::Rust(_)
            | AnyScanner::R(_)
            | AnyScanner::Html(_) => true,
            AnyScanner::Bash(b) => !b.mutated,
            _ => false,
        }
    }

    #[inline(always)]
    pub(crate) fn scan(&mut self, lx: &mut ScanLexer, valid: &[bool]) -> bool {
        match self {
            AnyScanner::Bash(s) => s.scan(lx, valid),
            AnyScanner::Ruby(s) => s.scan(lx, valid),
            AnyScanner::Kotlin(s) => s.scan(lx, valid),
            AnyScanner::Css(s) => s.scan(lx, valid),
            AnyScanner::Elm(s) => s.scan(lx, valid),
            AnyScanner::D(s) => s.scan(lx, valid),
            AnyScanner::Hcl(s) => s.scan(lx, valid),
            AnyScanner::CMake(s) => s.scan(lx, valid),
            AnyScanner::Erlang(s) => s.scan(lx, valid),
            AnyScanner::Gleam(s) => s.scan(lx, valid),
            AnyScanner::PowerShell(s) => s.scan(lx, valid),
            AnyScanner::R(s) => s.scan(lx, valid),
            AnyScanner::Elixir(s) => s.scan(lx, valid),
            AnyScanner::Ocaml(s) => s.scan(lx, valid),
            AnyScanner::Dockerfile(s) => s.scan(lx, valid),
            AnyScanner::Nix(s) => s.scan(lx, valid),
            AnyScanner::Julia(s) => s.scan(lx, valid),
            AnyScanner::Dart(s) => s.scan(lx, valid),
            AnyScanner::Html(s) => s.scan(lx, valid),
            AnyScanner::Python(s) => s.scan(lx, valid),
            AnyScanner::Cpp(s) => s.scan(lx, valid),
            AnyScanner::Lua(s) => s.scan(lx, valid),
            AnyScanner::Toml(s) => s.scan(lx, valid),
            AnyScanner::Php(s) => s.scan(lx, valid),
            AnyScanner::CSharp(s) => s.scan(lx, valid),
            AnyScanner::Rust(s) => s.scan(lx, valid),
            AnyScanner::Js(s) => s.scan(lx, valid),
            AnyScanner::Ts(s) => s.scan(lx, valid),
        }
    }

    #[inline(always)]
    pub(crate) fn serialize(&self, out: &mut Vec<u8>) {
        match self {
            AnyScanner::Bash(s) => s.serialize(out),
            AnyScanner::Ruby(s) => s.serialize(out),
            AnyScanner::Kotlin(s) => s.serialize(out),
            AnyScanner::Elm(s) => s.serialize(out),
            AnyScanner::Hcl(s) => s.serialize(out),
            AnyScanner::CMake(s) => s.serialize(out),
            AnyScanner::R(s) => s.serialize(out),
            AnyScanner::Ocaml(s) => s.serialize(out),
            AnyScanner::Dockerfile(s) => s.serialize(out),
            AnyScanner::Html(s) => s.serialize(out),
            AnyScanner::Python(s) => s.serialize(out),
            AnyScanner::Cpp(s) => s.serialize(out),
            AnyScanner::Lua(s) => s.serialize(out),
            AnyScanner::Php(s) => s.serialize(out),
            AnyScanner::CSharp(s) => s.serialize(out),
            AnyScanner::Rust(s) => s.serialize(out),
            _ => {}
        }
    }

    #[inline(always)]
    pub(crate) fn deserialize(&mut self, data: &[u8]) {
        match self {
            AnyScanner::Bash(s) => s.deserialize(data),
            AnyScanner::Ruby(s) => s.deserialize(data),
            AnyScanner::Kotlin(s) => s.deserialize(data),
            AnyScanner::Elm(s) => s.deserialize(data),
            AnyScanner::Hcl(s) => s.deserialize(data),
            AnyScanner::CMake(s) => s.deserialize(data),
            AnyScanner::R(s) => s.deserialize(data),
            AnyScanner::Ocaml(s) => s.deserialize(data),
            AnyScanner::Dockerfile(s) => s.deserialize(data),
            AnyScanner::Html(s) => s.deserialize(data),
            AnyScanner::Python(s) => s.deserialize(data),
            AnyScanner::Cpp(s) => s.deserialize(data),
            AnyScanner::Lua(s) => s.deserialize(data),
            AnyScanner::Php(s) => s.deserialize(data),
            AnyScanner::CSharp(s) => s.deserialize(data),
            AnyScanner::Rust(s) => s.deserialize(data),
            _ => {}
        }
    }
}

pub(crate) fn create_any(name: &str) -> Option<Box<AnyScanner>> {
    Some(Box::new(match name {
        "bash" => AnyScanner::Bash(bash::Bash::default()),
        "ruby" => AnyScanner::Ruby(ruby::Ruby::default()),
        "kotlin" => AnyScanner::Kotlin(kotlin::Kotlin::default()),
        "css" => AnyScanner::Css(css::Css),
        "elm" => AnyScanner::Elm(elm::Elm::default()),
        "d" => AnyScanner::D(d::D),
        "hcl" => AnyScanner::Hcl(hcl::Hcl::default()),
        "cmake" => AnyScanner::CMake(cmake::CMake::default()),
        "erlang" => AnyScanner::Erlang(erlang::Erlang),
        "gleam" => AnyScanner::Gleam(gleam::Gleam),
        "powershell" => AnyScanner::PowerShell(powershell::PowerShell),
        "r" => AnyScanner::R(r::R::default()),
        "elixir" => AnyScanner::Elixir(elixir::Elixir),
        "ocaml" | "ocaml_interface" | "ocaml_type" => AnyScanner::Ocaml(ocaml::Ocaml::default()),
        "dockerfile" => AnyScanner::Dockerfile(dockerfile::Dockerfile::default()),
        "nix" => AnyScanner::Nix(nix::Nix),
        "julia" => AnyScanner::Julia(julia::Julia),
        "dart" => AnyScanner::Dart(dart::Dart),
        "html" => AnyScanner::Html(html::Html::default()),
        "svelte" => AnyScanner::Html(html::Html::svelte()),
        "vue" => AnyScanner::Html(html::Html::vue()),
        "python" => AnyScanner::Python(python::Python::default()),
        "cpp" => AnyScanner::Cpp(cpp::Cpp::default()),
        "lua" => AnyScanner::Lua(lua::Lua::default()),
        "toml" => AnyScanner::Toml(toml::Toml),
        "php" | "php_only" => AnyScanner::Php(php::Php::default()),
        "csharp" | "c_sharp" => AnyScanner::CSharp(csharp::CSharp::default()),
        "rust" => AnyScanner::Rust(rust::Rust::default()),
        "javascript" => AnyScanner::Js(js::Js),
        "typescript" | "tsx" => AnyScanner::Ts(ts::Ts),
        _ => return None,
    }))
}

/// 按语法名创建扫描器，没有移植的语法返回 `None`。
pub fn create(name: &str) -> Option<Box<dyn Scanner>> {
    Some(match name {
        "bash" => Box::new(bash::Bash::default()),
        "ruby" => Box::new(ruby::Ruby::default()),
        "kotlin" => Box::new(kotlin::Kotlin::default()),
        "css" => Box::new(css::Css),
        "elm" => Box::new(elm::Elm::default()),
        "d" => Box::new(d::D),
        "hcl" => Box::new(hcl::Hcl::default()),
        "cmake" => Box::new(cmake::CMake::default()),
        "erlang" => Box::new(erlang::Erlang),
        "gleam" => Box::new(gleam::Gleam),
        "powershell" => Box::new(powershell::PowerShell),
        "r" => Box::new(r::R::default()),
        "elixir" => Box::new(elixir::Elixir),
        "ocaml" | "ocaml_interface" | "ocaml_type" => Box::new(ocaml::Ocaml::default()),
        "dockerfile" => Box::new(dockerfile::Dockerfile::default()),
        "nix" => Box::new(nix::Nix),
        "julia" => Box::new(julia::Julia),
        "dart" => Box::new(dart::Dart),
        "html" => Box::new(html::Html::default()),
        "svelte" => Box::new(html::Html::svelte()),
        "vue" => Box::new(html::Html::vue()),
        "python" => Box::new(python::Python::default()),
        "cpp" => Box::new(cpp::Cpp::default()),
        "lua" => Box::new(lua::Lua::default()),
        "toml" => Box::new(toml::Toml),
        "php" | "php_only" => Box::new(php::Php::default()),
        "csharp" | "c_sharp" => Box::new(csharp::CSharp::default()),
        "rust" => Box::new(rust::Rust::default()),
        "javascript" => Box::new(js::Js),
        "typescript" | "tsx" => Box::new(ts::Ts),
        _ => return None,
    })
}

/// 交给扫描器的词法器视图（缓存当前前瞻码点与字节宽，`lookahead()` 零解码零分支）。
///
/// 输入不可信：操作次数有上限，超限后表现为输入结束，保证扫描一定终止。
pub struct ScanLexer<'l, 'a> {
    lx: &'l mut Lexer<'a>,
    ops: usize,
    limit: usize,
    pub result: u16,
    cur: char,
    cur_len: u8,
    at_eof: bool,
    has_deadline: bool,
}

impl<'l, 'a> ScanLexer<'l, 'a> {
    #[inline(always)]
    pub fn new(lx: &'l mut Lexer<'a>) -> Self {
        let i = lx.pos.bytes as usize;
        let len = lx.input.len();
        let limit = len.saturating_sub(i) + 4096;
        let has_deadline = lx.deadline.is_some();
        let (cur, cur_len, at_eof) = if lx.timed_out || i >= len {
            ('\0', 0, true)
        } else {
            // SAFETY: `i < len`。
            let b = unsafe { *lx.input.get_unchecked(i) };
            if b < 0x80 {
                (b as char, 1, false)
            } else {
                let (c, n) = decode_at(lx.input, i);
                (char::from_u32(c).unwrap_or('\u{FFFD}'), n as u8, false)
            }
        };
        ScanLexer {
            lx,
            ops: 0,
            limit,
            result: 0,
            cur,
            cur_len,
            at_eof,
            has_deadline,
        }
    }

    #[inline(always)]
    fn reload_cur(&mut self) {
        let i = self.lx.pos.bytes as usize;
        let len = self.lx.input.len();
        if i < len {
            // SAFETY: `i < len`。
            let b = unsafe { *self.lx.input.get_unchecked(i) };
            if b < 0x80 {
                self.cur = b as char;
                self.cur_len = 1;
            } else {
                let (c, n) = decode_at(self.lx.input, i);
                self.cur = char::from_u32(c).unwrap_or('\u{FFFD}');
                self.cur_len = n as u8;
            }
        } else {
            self.cur = '\0';
            self.cur_len = 0;
            self.at_eof = true;
        }
    }

    /// 当前前瞻字符，输入结束返回 '\0'（寄存器直读）。
    #[inline(always)]
    pub fn lookahead(&self) -> char {
        self.cur
    }
    #[inline(always)]
    pub fn eof(&self) -> bool {
        self.at_eof
    }
    /// 前进一个字符；`skip` 为真时该字符算作记号前的空白。
    #[inline(always)]
    pub fn advance(&mut self, skip: bool) {
        self.ops += 1;
        if self.has_deadline && (self.ops & 4095) == 0 && self.lx.check_deadline() {
            self.cur = '\0';
            self.cur_len = 0;
            self.at_eof = true;
            return;
        }
        if self.ops > self.limit {
            self.cur = '\0';
            self.cur_len = 0;
            self.at_eof = true;
            return;
        }
        if !self.at_eof {
            self.lx.pos.bytes += self.cur_len as u32;
            if self.cur == '\n' {
                self.lx.pos.rows += 1;
            }
            if skip {
                self.lx.token_start = self.lx.pos;
            }
            self.reload_cur();
        } else if skip {
            self.lx.token_start = self.lx.pos;
        }
    }
    #[inline(always)]
    pub fn skip(&mut self) {
        self.advance(true);
    }
    #[inline(always)]
    pub fn next(&mut self) {
        self.advance(false);
    }
    #[inline(always)]
    pub fn mark_end(&mut self) {
        self.lx.mark_end();
    }
    #[inline(always)]
    pub fn set_result(&mut self, sym: u16) {
        self.result = sym;
    }
    /// 当前位置在行内的列号（按字符计）。
    #[inline]
    pub fn column(&mut self) -> u32 {
        self.lx.column()
    }

    /// 向量化跳过/前进至行尾（`\n` 或 EOF），用于行注释与文档注释扫描器热路径。
    #[inline]
    pub(crate) fn advance_to_newline(&mut self, skip: bool) {
        if self.at_eof || self.cur == '\n' {
            return;
        }
        // 在无超限/截止时间冲突的前提下批量推进纯 ASCII 前缀（不含 `\n`）
        let rem_ops = self.limit.saturating_sub(self.ops);
        if rem_ops < 32 || self.has_deadline {
            while !self.at_eof && self.cur != '\n' {
                self.advance(skip);
            }
            return;
        }
        let start = self.lx.pos.bytes as usize;
        let rest = &self.lx.input[start..];
        let step = hw::find_byte(rest, b'\n').unwrap_or(rest.len());
        if step > 0 && step <= rem_ops {
            self.lx.pos.bytes = (start + step) as u32;
            self.ops += step;
            if skip {
                self.lx.token_start = self.lx.pos;
            }
            self.reload_cur();
        } else {
            while !self.at_eof && self.cur != '\n' {
                self.advance(skip);
            }
        }
    }
}

/// 对应 C 的 `iswspace`（C.UTF-8 区域：不含不换行空格），ASCII 路径 2 周期位掩码无分支。
#[inline(always)]
pub fn is_space(c: char) -> bool {
    let u = c as u32;
    if u < 64 {
        return ((0x0000_0001_0000_3E00u64 >> u) & 1) != 0;
    }
    if u < 128 {
        return false;
    }
    c.is_whitespace() && !matches!(c, '\u{85}' | '\u{a0}' | '\u{2007}' | '\u{202f}')
}

/// 对应 C 的 `iswalpha`，ASCII 快速路径。
#[inline(always)]
pub fn is_alpha(c: char) -> bool {
    let u = c as u32;
    if u < 128 {
        return (u as u8).is_ascii_alphabetic();
    }
    c.is_alphabetic()
}

#[cfg(test)]
mod tests {
    use super::{is_alpha, is_space};

    #[test]
    fn fast_is_space_and_is_alpha_match_std_all_unicode() {
        for cp in 0u32..=0x10FFFF {
            let Some(c) = char::from_u32(cp) else {
                continue;
            };
            let orig_sp = c.is_whitespace()
                && !matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}')
                && c != '\u{85}';
            assert_eq!(is_space(c), orig_sp, "is_space mismatch at U+{cp:04X}");
            assert_eq!(
                is_alpha(c),
                c.is_alphabetic(),
                "is_alpha mismatch at U+{cp:04X}"
            );
        }
    }
}
