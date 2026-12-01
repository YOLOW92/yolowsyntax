//! HTML 外部扫描器，移植自 tree-sitter-html 的 `src/scanner.c` 与 `src/tag.h`
//! （MIT，Copyright (c) 2014 Max Brunsfeld）。标签编号与官方枚举一致，序列化格式相同。

use super::{MAX_SERIALIZED, ScanLexer, Scanner, is_space};

const START_TAG_NAME: usize = 0;
const SCRIPT_START_TAG_NAME: usize = 1;
const STYLE_START_TAG_NAME: usize = 2;
const END_TAG_NAME: usize = 3;
const ERRONEOUS_END_TAG_NAME: usize = 4;
const SELF_CLOSING_TAG_DELIMITER: usize = 5;
const IMPLICIT_END_TAG: usize = 6;
const RAW_TEXT: usize = 7;
const COMMENT: usize = 8;

/// 空元素（官方枚举里排在 `END_OF_VOID_TAGS` 之前）。
const VOID_NAMES: [&str; 23] = [
    "AREA", "BASE", "BASEFONT", "BGSOUND", "BR", "COL", "COMMAND", "EMBED", "FRAME", "HR", "IMAGE",
    "IMG", "INPUT", "ISINDEX", "KEYGEN", "LINK", "MENUITEM", "META", "NEXTID", "PARAM", "SOURCE",
    "TRACK", "WBR",
];
const END_OF_VOID_TAGS: u8 = 23;
/// 其余元素，编号从 `END_OF_VOID_TAGS + 1` 起，顺序与官方枚举一致。
const OTHER_NAMES: [&str; 102] = [
    "A",
    "ABBR",
    "ADDRESS",
    "ARTICLE",
    "ASIDE",
    "AUDIO",
    "B",
    "BDI",
    "BDO",
    "BLOCKQUOTE",
    "BODY",
    "BUTTON",
    "CANVAS",
    "CAPTION",
    "CITE",
    "CODE",
    "COLGROUP",
    "DATA",
    "DATALIST",
    "DD",
    "DEL",
    "DETAILS",
    "DFN",
    "DIALOG",
    "DIV",
    "DL",
    "DT",
    "EM",
    "FIELDSET",
    "FIGCAPTION",
    "FIGURE",
    "FOOTER",
    "FORM",
    "H1",
    "H2",
    "H3",
    "H4",
    "H5",
    "H6",
    "HEAD",
    "HEADER",
    "HGROUP",
    "HTML",
    "I",
    "IFRAME",
    "INS",
    "KBD",
    "LABEL",
    "LEGEND",
    "LI",
    "MAIN",
    "MAP",
    "MARK",
    "MATH",
    "MENU",
    "METER",
    "NAV",
    "NOSCRIPT",
    "OBJECT",
    "OL",
    "OPTGROUP",
    "OPTION",
    "OUTPUT",
    "P",
    "PICTURE",
    "PRE",
    "PROGRESS",
    "Q",
    "RB",
    "RP",
    "RT",
    "RTC",
    "RUBY",
    "S",
    "SAMP",
    "SCRIPT",
    "SECTION",
    "SELECT",
    "SLOT",
    "SMALL",
    "SPAN",
    "STRONG",
    "STYLE",
    "SUB",
    "SUMMARY",
    "SUP",
    "SVG",
    "TABLE",
    "TBODY",
    "TD",
    "TEMPLATE",
    "TEXTAREA",
    "TFOOT",
    "TH",
    "THEAD",
    "TIME",
    "TITLE",
    "TR",
    "U",
    "UL",
    "VAR",
    "VIDEO",
];
const CUSTOM: u8 = 126;
const END_: u8 = 127;

const NOT_IN_PARAGRAPHS: [&str; 26] = [
    "ADDRESS",
    "ARTICLE",
    "ASIDE",
    "BLOCKQUOTE",
    "DETAILS",
    "DIV",
    "DL",
    "FIELDSET",
    "FIGCAPTION",
    "FIGURE",
    "FOOTER",
    "FORM",
    "H1",
    "H2",
    "H3",
    "H4",
    "H5",
    "H6",
    "HEADER",
    "HR",
    "MAIN",
    "NAV",
    "OL",
    "P",
    "PRE",
    "SECTION",
];

#[derive(Clone, PartialEq, Eq)]
struct Tag {
    kind: u8,
    custom: Vec<u8>,
}

const fn bytes_cmp(a: &[u8], b: &[u8]) -> core::cmp::Ordering {
    let mut i = 0;
    let n = if a.len() < b.len() { a.len() } else { b.len() };
    while i < n {
        if a[i] < b[i] {
            return core::cmp::Ordering::Less;
        }
        if a[i] > b[i] {
            return core::cmp::Ordering::Greater;
        }
        i += 1;
    }
    if a.len() < b.len() {
        core::cmp::Ordering::Less
    } else if a.len() > b.len() {
        core::cmp::Ordering::Greater
    } else {
        core::cmp::Ordering::Equal
    }
}

const fn tag_id_const(name: &[u8]) -> u8 {
    let mut i = 0;
    while i < VOID_NAMES.len() {
        if matches!(
            bytes_cmp(VOID_NAMES[i].as_bytes(), name),
            core::cmp::Ordering::Equal
        ) {
            return i as u8;
        }
        i += 1;
    }
    let mut j = 0;
    while j < OTHER_NAMES.len() {
        if matches!(
            bytes_cmp(OTHER_NAMES[j].as_bytes(), name),
            core::cmp::Ordering::Equal
        ) {
            return END_OF_VOID_TAGS + 1 + j as u8;
        }
        j += 1;
    }
    CUSTOM
}

// 编译期证明 `VOID_NAMES` 与 `OTHER_NAMES` 均严格升序，保证运行时二分查找 100% 精确。
const _: () = {
    let mut i = 1;
    while i < VOID_NAMES.len() {
        assert!(matches!(
            bytes_cmp(VOID_NAMES[i - 1].as_bytes(), VOID_NAMES[i].as_bytes()),
            core::cmp::Ordering::Less
        ));
        i += 1;
    }
    let mut j = 1;
    while j < OTHER_NAMES.len() {
        assert!(matches!(
            bytes_cmp(OTHER_NAMES[j - 1].as_bytes(), OTHER_NAMES[j].as_bytes()),
            core::cmp::Ordering::Less
        ));
        j += 1;
    }
};

const TAG_COL: u8 = tag_id_const(b"COL");
const TAG_COLGROUP: u8 = tag_id_const(b"COLGROUP");
const TAG_DD: u8 = tag_id_const(b"DD");
const TAG_DT: u8 = tag_id_const(b"DT");
const TAG_LI: u8 = tag_id_const(b"LI");
const TAG_OPTGROUP: u8 = tag_id_const(b"OPTGROUP");
const TAG_P: u8 = tag_id_const(b"P");
const TAG_RB: u8 = tag_id_const(b"RB");
const TAG_RP: u8 = tag_id_const(b"RP");
const TAG_RT: u8 = tag_id_const(b"RT");
const TAG_TD: u8 = tag_id_const(b"TD");
const TAG_TH: u8 = tag_id_const(b"TH");
const TAG_TR: u8 = tag_id_const(b"TR");
const TAG_HTML: u8 = tag_id_const(b"HTML");
const TAG_HEAD: u8 = tag_id_const(b"HEAD");
const TAG_BODY: u8 = tag_id_const(b"BODY");
const TAG_SCRIPT: u8 = tag_id_const(b"SCRIPT");
const TAG_STYLE: u8 = tag_id_const(b"STYLE");
const TAG_TEMPLATE: u8 = tag_id_const(b"TEMPLATE");

const NOT_IN_PARAGRAPHS_MASK: u128 = {
    let mut m = 0u128;
    let mut i = 0;
    while i < NOT_IN_PARAGRAPHS.len() {
        let id = tag_id_const(NOT_IN_PARAGRAPHS[i].as_bytes());
        assert!(id < 128);
        m |= 1u128 << id;
        i += 1;
    }
    m
};

#[inline]
fn cmp_upper_vs_lower(upper_table: &[u8], lower_input: &[u8]) -> core::cmp::Ordering {
    let n = upper_table.len().min(lower_input.len());
    for i in 0..n {
        let a = upper_table[i].to_ascii_lowercase();
        let b = lower_input[i];
        if a != b {
            return a.cmp(&b);
        }
    }
    upper_table.len().cmp(&lower_input.len())
}

/// `lower`：Svelte 的标签名保留大小写，表里的名字按小写比较（大写开头的是组件，算自定义）；零堆分配 O(log N) 二分。
#[inline]
fn type_for_name(name: &[u8], lower: bool) -> u8 {
    if lower {
        if let Ok(i) = VOID_NAMES.binary_search_by(|n| cmp_upper_vs_lower(n.as_bytes(), name)) {
            return i as u8;
        }
        if let Ok(i) = OTHER_NAMES.binary_search_by(|n| cmp_upper_vs_lower(n.as_bytes(), name)) {
            return END_OF_VOID_TAGS + 1 + i as u8;
        }
    } else {
        if let Ok(i) = VOID_NAMES.binary_search_by(|n| n.as_bytes().cmp(name)) {
            return i as u8;
        }
        if let Ok(i) = OTHER_NAMES.binary_search_by(|n| n.as_bytes().cmp(name)) {
            return END_OF_VOID_TAGS + 1 + i as u8;
        }
    }
    CUSTOM
}

impl Tag {
    #[inline]
    fn for_name_slice(name: &[u8], lower: bool) -> Tag {
        let kind = type_for_name(name, lower);
        Tag {
            kind,
            custom: if kind == CUSTOM {
                name.to_vec()
            } else {
                Vec::new()
            },
        }
    }

    #[inline(always)]
    fn is_void(&self) -> bool {
        self.kind < END_OF_VOID_TAGS
    }

    #[inline(always)]
    fn can_contain(&self, other: &Tag) -> bool {
        let c = other.kind;
        match self.kind {
            TAG_LI => c != TAG_LI,
            TAG_DT | TAG_DD => c != TAG_DT && c != TAG_DD,
            TAG_P => c >= 128 || ((NOT_IN_PARAGRAPHS_MASK >> c) & 1) == 0,
            TAG_COLGROUP => c == TAG_COL,
            TAG_RB | TAG_RT | TAG_RP => c != TAG_RB && c != TAG_RT && c != TAG_RP,
            TAG_OPTGROUP => c != TAG_OPTGROUP,
            TAG_TR => c != TAG_TR,
            TAG_TD | TAG_TH => c != TAG_TD && c != TAG_TH && c != TAG_TR,
            _ => true,
        }
    }
}

#[derive(Default)]
pub struct Html {
    tags: Vec<Tag>,
    /// Svelte 变体：标签名保留大小写、允许 `.`，并多出花括号相关的记号。
    svelte: bool,
    /// Vue 变体：多出文本片段、插值文本和 `<template>` 开始标签名。
    vue: bool,
}

impl Html {
    pub fn svelte() -> Html {
        Html {
            tags: Vec::new(),
            svelte: true,
            vue: false,
        }
    }

    pub fn vue() -> Html {
        Html {
            tags: Vec::new(),
            svelte: false,
            vue: true,
        }
    }
}

#[inline(always)]
fn upper(c: char) -> u8 {
    let u = c as u32;
    if u < 128 {
        (u as u8).to_ascii_uppercase()
    } else {
        c.to_uppercase().next().unwrap_or(c) as u32 as u8
    }
}

/// 栈内 32 字节小缓冲扫描标签名，99% 标准 HTML/Svelte 标签零堆分配。
struct TagNameBuf {
    inline: [u8; 32],
    len: usize,
    overflow: Vec<u8>,
}

impl TagNameBuf {
    #[inline(always)]
    fn new() -> Self {
        Self {
            inline: [0; 32],
            len: 0,
            overflow: Vec::new(),
        }
    }
    #[inline(always)]
    fn push(&mut self, b: u8) {
        if self.overflow.is_empty() && self.len < 32 {
            self.inline[self.len] = b;
            self.len += 1;
        } else {
            if self.overflow.is_empty() {
                self.overflow.reserve(64);
                self.overflow.extend_from_slice(&self.inline[..self.len]);
            }
            self.overflow.push(b);
        }
    }
    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }
    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.len == 0 && self.overflow.is_empty()
    }
}

#[inline]
fn scan_tag_name(lx: &mut ScanLexer, svelte: bool) -> TagNameBuf {
    let mut name = TagNameBuf::new();
    loop {
        let c = lx.lookahead();
        let u = c as u32;
        let ok = if u < 128 {
            let b = u as u8;
            b.is_ascii_alphanumeric() || b == b'-' || b == b':' || (svelte && b == b'.')
        } else {
            c.is_alphanumeric()
        };
        if !ok {
            break;
        }
        name.push(if svelte { u as u8 } else { upper(c) });
        lx.next();
    }
    name
}

fn scan_comment(lx: &mut ScanLexer) -> bool {
    if lx.lookahead() != '-' {
        return false;
    }
    lx.next();
    if lx.lookahead() != '-' {
        return false;
    }
    lx.next();
    let mut dashes = 0u32;
    while lx.lookahead() != '\0' {
        match lx.lookahead() {
            '-' => dashes += 1,
            '>' if dashes >= 2 => {
                lx.set_result(COMMENT as u16);
                lx.next();
                lx.mark_end();
                return true;
            }
            _ => dashes = 0,
        }
        lx.next();
    }
    false
}

impl Html {
    fn scan_raw_text(&mut self, lx: &mut ScanLexer) -> bool {
        let Some(top) = self.tags.last() else {
            return false;
        };
        lx.mark_end();
        let delim: &[u8] = if top.kind == TAG_SCRIPT {
            b"</SCRIPT"
        } else {
            b"</STYLE"
        };
        let mut idx = 0;
        while lx.lookahead() != '\0' {
            if upper(lx.lookahead()) == delim[idx] {
                idx += 1;
                if idx == delim.len() {
                    break;
                }
                lx.next();
            } else {
                idx = 0;
                lx.next();
                lx.mark_end();
            }
        }
        lx.set_result(RAW_TEXT as u16);
        true
    }

    fn scan_implicit_end_tag(&mut self, lx: &mut ScanLexer) -> bool {
        let mut closing = false;
        if lx.lookahead() == '/' {
            closing = true;
            lx.next();
        } else if self.tags.last().is_some_and(Tag::is_void) {
            self.tags.pop();
            lx.set_result(IMPLICIT_END_TAG as u16);
            return true;
        }
        let name = scan_tag_name(lx, self.svelte);
        if name.is_empty() && !lx.eof() {
            return false;
        }
        let next = Tag::for_name_slice(name.as_slice(), self.svelte);
        if closing {
            if self.tags.last() == Some(&next) {
                return false;
            }
            if self.tags.iter().any(|t| t.kind == next.kind) {
                self.tags.pop();
                lx.set_result(IMPLICIT_END_TAG as u16);
                return true;
            }
        } else if let Some(parent) = self.tags.last()
            && (!parent.can_contain(&next)
                || (matches!(parent.kind, TAG_HTML | TAG_HEAD | TAG_BODY) && lx.eof()))
        {
            self.tags.pop();
            lx.set_result(IMPLICIT_END_TAG as u16);
            return true;
        }
        false
    }

    fn scan_start_tag_name(&mut self, lx: &mut ScanLexer) -> bool {
        let name = scan_tag_name(lx, self.svelte);
        if name.is_empty() {
            return false;
        }
        let tag = Tag::for_name_slice(name.as_slice(), self.svelte);
        let sym = if self.vue && tag.kind == TAG_TEMPLATE {
            super::vue::TEMPLATE_START_TAG_NAME
        } else if tag.kind == TAG_SCRIPT {
            SCRIPT_START_TAG_NAME
        } else if tag.kind == TAG_STYLE {
            STYLE_START_TAG_NAME
        } else {
            START_TAG_NAME
        };
        self.tags.push(tag);
        lx.set_result(sym as u16);
        true
    }

    fn scan_end_tag_name(&mut self, lx: &mut ScanLexer) -> bool {
        let name = scan_tag_name(lx, self.svelte);
        if name.is_empty() {
            return false;
        }
        let s = name.as_slice();
        let kind = type_for_name(s, self.svelte);
        let matches_top = self
            .tags
            .last()
            .is_some_and(|top| top.kind == kind && (kind != CUSTOM || top.custom.as_slice() == s));
        if matches_top {
            self.tags.pop();
            lx.set_result(END_TAG_NAME as u16);
        } else {
            lx.set_result(ERRONEOUS_END_TAG_NAME as u16);
        }
        true
    }
}

impl Scanner for Html {
    fn scan(&mut self, lx: &mut ScanLexer, v: &[bool]) -> bool {
        if self.vue
            && let Some(r) = super::vue::pre_scan(lx, v)
        {
            return r;
        }
        if v[RAW_TEXT] && !v[START_TAG_NAME] && !v[END_TAG_NAME] {
            return self.scan_raw_text(lx);
        }
        if self.svelte
            && let Some(r) = super::svelte::pre_scan(lx, v)
        {
            return r;
        }
        while is_space(lx.lookahead()) {
            lx.skip();
        }
        match lx.lookahead() {
            '<' => {
                lx.mark_end();
                lx.next();
                if lx.lookahead() == '!' {
                    lx.next();
                    return scan_comment(lx);
                }
                if v[IMPLICIT_END_TAG] {
                    return self.scan_implicit_end_tag(lx);
                }
            }
            c @ ('\0' | '{') if c == '\0' || self.svelte => {
                if v[IMPLICIT_END_TAG] {
                    return self.scan_implicit_end_tag(lx);
                }
            }
            '/' => {
                if v[SELF_CLOSING_TAG_DELIMITER] {
                    lx.next();
                    if lx.lookahead() == '>' {
                        lx.next();
                        if !self.tags.is_empty() {
                            self.tags.pop();
                            lx.set_result(SELF_CLOSING_TAG_DELIMITER as u16);
                        }
                        return true;
                    }
                    return false;
                }
            }
            _ => {
                if (v[START_TAG_NAME] || v[END_TAG_NAME]) && !v[RAW_TEXT] {
                    return if v[START_TAG_NAME] {
                        self.scan_start_tag_name(lx)
                    } else {
                        self.scan_end_tag_name(lx)
                    };
                }
            }
        }
        false
    }

    fn serialize(&self, out: &mut Vec<u8>) {
        let count = self.tags.len().min(u16::MAX as usize) as u16;
        let base = out.len();
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&count.to_le_bytes());
        let mut done = 0u16;
        while done < count {
            let t = &self.tags[done as usize];
            if t.kind == CUSTOM {
                let n = t.custom.len().min(255);
                if out.len() - base + 2 + n >= MAX_SERIALIZED {
                    break;
                }
                out.push(t.kind);
                out.push(n as u8);
                out.extend_from_slice(&t.custom[..n]);
            } else {
                if out.len() - base + 1 >= MAX_SERIALIZED {
                    break;
                }
                out.push(t.kind);
            }
            done += 1;
        }
        out[base..base + 2].copy_from_slice(&done.to_le_bytes());
    }

    fn deserialize(&mut self, d: &[u8]) {
        self.tags.clear();
        if d.len() < 4 {
            return;
        }
        let serialized = u16::from_le_bytes([d[0], d[1]]) as usize;
        let count = u16::from_le_bytes([d[2], d[3]]) as usize;
        let mut p = 4;
        let mut i = 0;
        while i < serialized && p < d.len() {
            let kind = d[p];
            p += 1;
            let mut custom = Vec::new();
            if kind == CUSTOM {
                if p >= d.len() {
                    break;
                }
                let n = (d[p] as usize).min(d.len() - p - 1);
                p += 1;
                custom = d[p..p + n].to_vec();
                p += n;
            }
            self.tags.push(Tag { kind, custom });
            i += 1;
        }
        while self.tags.len() < count {
            self.tags.push(Tag {
                kind: END_,
                custom: Vec::new(),
            });
        }
    }
}
