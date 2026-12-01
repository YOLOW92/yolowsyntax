//! 语法表的内存格式与紧凑二进制序列化。
//!
//! 表由 `convert` 从 tree-sitter 生成的 `parser.c` 转换而来，运行时只读本模块的结构。

use crate::accel::{
    DenseTable, FA_EMPTY, FastParseMeta, KeywordTable, LexAccel, SparseEntries,
    build_fast_parse_meta, build_lex_accel, build_sparse_entries,
};
use crate::hw;

/// 解析动作表中的一个动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// 动作表入口头：后面紧跟 n 个动作。
    Header(u16),
    Shift {
        state: u16,
        extra: bool,
        repetition: bool,
    },
    Reduce {
        symbol: u16,
        count: u16,
        dprec: i16,
        prod: u16,
    },
    Accept,
    Recover,
}

/// 词法状态机里一段连续码点的行为（码点域 0..=0x110000，0x110000 表示输入结束）。
/// 紧凑 8 字节布局：`packed` 低 14 位存目标状态，高 2 位存动作类型（0 结束，1 前进，2 跳过）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seg {
    pub lo: u32,
    /// 走到这一段之前已经执行过的 ACCEPT_TOKEN 符号，`NO_SYM` 表示没有。
    pub accept: u16,
    pub packed: u16,
}

impl Seg {
    #[inline]
    pub const fn new(lo: u32, accept: u16, kind: u8, target: u16) -> Self {
        Self {
            lo,
            accept,
            packed: ((kind as u16) << 14) | (target & 0x3FFF),
        }
    }
    #[inline]
    pub const fn kind(self) -> u8 {
        (self.packed >> 14) as u8
    }
    #[inline]
    pub const fn target(self) -> u16 {
        self.packed & 0x3FFF
    }
}

pub const NO_SYM: u16 = 0xFFFF;
pub const EOF_CP: u32 = 0x110000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LexTable {
    pub starts: Vec<u32>,
    pub segs: Vec<Seg>,
    pub(crate) accel: LexAccel,
}

impl LexTable {
    /// 构建 Moore 因子化 + 行去重 + 等价类 + SIMD 自环加速表。
    pub(crate) fn build_accel(&mut self) {
        self.accel = build_lex_accel(self);
    }

    /// 在某个词法状态里按码点查段。
    #[inline]
    pub fn find(&self, state: u16, cp: u32) -> Seg {
        let (a, b) = (
            self.starts[state as usize] as usize,
            self.starts[state as usize + 1] as usize,
        );
        let s = &self.segs[a..b];
        if s.is_empty() {
            return Seg::new(0, NO_SYM, 0, 0);
        }
        let i = s.partition_point(|x| x.lo <= cp);
        s[i.saturating_sub(1)]
    }
    #[inline(always)]
    pub fn state_count(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Language {
    pub name: String,
    pub abi_version: u32,
    pub symbol_count: u32,
    pub alias_count: u32,
    pub token_count: u32,
    pub external_token_count: u32,
    pub state_count: u32,
    pub large_state_count: u32,
    pub production_id_count: u32,
    pub field_count: u32,
    pub max_alias_sequence_length: u32,
    pub keyword_capture_token: u16,
    pub symbol_names: Vec<String>,
    pub public_symbol_map: Vec<u16>,
    /// 位 0 可见，位 1 具名，位 2 supertype。
    pub symbol_metadata: Vec<u8>,
    pub field_names: Vec<String>,
    /// 每个 production 的字段映射切片 (index, length)。
    pub field_map_slices: Vec<(u16, u16)>,
    /// (字段 id, 子节点序号, 是否继承)
    pub field_map_entries: Vec<(u16, u8, bool)>,
    pub alias_sequences: Vec<u16>,
    pub non_terminal_alias_map: Vec<u16>,
    pub primary_state_ids: Vec<u16>,
    /// 每个解析状态的词法状态。
    pub lex_modes: Vec<u16>,
    /// 每个解析状态使用的保留字集合编号（0 表示没有）。
    pub reserved_set: Vec<u8>,
    /// 保留字集合，按 `max_reserved` 个一行展平，行内遇到 0 结束。
    pub reserved_words: Vec<u16>,
    pub max_reserved: u32,
    pub state_start: Vec<u32>,
    /// 高 16 位符号，低 16 位值，同一状态内按符号升序。
    pub entries: Vec<u32>,
    pub actions: Vec<Action>,
    pub lex: LexTable,
    pub keyword_lex: LexTable,
    /// 每个解析状态的外部词法状态（0 表示没有外部记号可用）。
    pub lex_ext: Vec<u16>,
    /// 外部记号序号到符号的映射。
    pub ext_symbol_map: Vec<u16>,
    /// 外部词法状态的有效记号表：按  一行展平，第 0 行全假（行宽为外部记号数）。
    pub ext_valid: Vec<bool>,
    pub(crate) dense: DenseTable,
    pub(crate) sparse: SparseEntries,
    pub(crate) fast: FastParseMeta,
    pub(crate) kw_table: KeywordTable,
}

pub const SYM_END: u16 = 0;
pub const SYM_ERROR: u16 = 0xFFFF;
pub const SYM_ERROR_REPEAT: u16 = 0xFFFE;

/// O(1) 稠密状态表元素预算（384K × u16 = 768 KiB），在受控常驻内存下让高比例状态直达单次访存。
const DENSE_U16_BUDGET: usize = 384 * 1024;

impl Language {
    /// 仅构建词法加速、关键字哈希表与动作内联元数据（不重建状态表）。
    fn build_non_table_accel(&mut self) {
        self.lex.build_accel();
        self.kw_table = if self.keyword_capture_token != 0 && self.keyword_lex.state_count() > 0 {
            KeywordTable::build(&self.keyword_lex)
        } else {
            KeywordTable::default()
        };
        if !self.kw_table.is_enabled() {
            self.keyword_lex.build_accel();
        }
        self.fast = build_fast_parse_meta(self);
    }

    /// 构建热状态 O(1) 扁平查找表、SoA 稀疏 SIMD 表、内联动作表与词法/关键字加速结构。
    pub(crate) fn build_accel(&mut self) {
        self.build_non_table_accel();
        let sc = self.state_count as usize;
        let stride = (self.symbol_count + self.alias_count) as usize;
        let cap_states = DENSE_U16_BUDGET / stride.max(1);
        let dense_states = sc.min(cap_states);
        if dense_states == 0 || stride == 0 {
            self.dense = DenseTable::default();
            self.sparse = build_sparse_entries(sc, 0, &self.state_start, &self.entries);
            return;
        }
        let mut data = vec![0u16; dense_states * stride];
        for s in 0..dense_states {
            let (a, b) = (
                self.state_start[s] as usize,
                self.state_start[s + 1] as usize,
            );
            let row = &mut data[s * stride..(s + 1) * stride];
            for &x in &self.entries[a..b] {
                let sym = (x >> 16) as usize;
                if sym < stride {
                    row[sym] = (x & 0xFFFF) as u16;
                }
            }
        }
        self.dense = DenseTable {
            states: dense_states,
            stride,
            stripped: false,
            data,
        };
        self.sparse = build_sparse_entries(sc, dense_states, &self.state_start, &self.entries);
    }

    #[cold]
    fn lookup_entries_fallback(&self, st: usize, symbol: u16) -> u16 {
        if st + 1 >= self.state_start.len() {
            return 0;
        }
        let (a, b) = (
            self.state_start[st] as usize,
            self.state_start[st + 1] as usize,
        );
        let e = &self.entries[a..b];
        let i = e.partition_point(|x| (x >> 16) < symbol as u32);
        if i < e.len() && (e[i] >> 16) == symbol as u32 {
            (e[i] & 0xFFFF) as u16
        } else {
            0
        }
    }

    /// 对应官方 `ts_language_lookup`：终结符得到动作下标，非终结符得到后继状态。
    #[inline(always)]
    pub fn lookup(&self, state: u16, symbol: u16) -> u16 {
        let st = state as usize;
        if st < self.dense.states {
            let sym = symbol as usize;
            return if sym < self.dense.stride {
                // SAFETY: `st < self.dense.states` 且 `sym < self.dense.stride`，
                // 构造时保证 `self.dense.data.len() == self.dense.states * self.dense.stride`。
                unsafe { *self.dense.data.get_unchecked(st * self.dense.stride + sym) }
            } else {
                0
            };
        }
        let rel = st - self.dense.states;
        if rel + 1 < self.sparse.starts.len() {
            // SAFETY: `rel + 1 < self.sparse.starts.len()`，且 `sparse.syms` 尾部附加 16 个 `0xFFFF` 哨兵。
            unsafe {
                let a = *self.sparse.starts.get_unchecked(rel) as usize;
                let b = *self.sparse.starts.get_unchecked(rel + 1) as usize;
                if let Some(off) =
                    hw::find_u16_sorted_padded(self.sparse.syms.as_ptr().add(a), b - a, symbol)
                {
                    return *self.sparse.vals.get_unchecked(a + off);
                }
            }
            return 0;
        }
        self.lookup_entries_fallback(st, symbol)
    }

    /// 仅在已验证 AVX2 的热循环内调用（16-wide `vpcmpeqw` 零 `vzeroupper` 内联版）。
    ///
    /// # Safety
    /// 调用方必须已确认当前 CPU 支持 AVX2。
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) unsafe fn lookup_avx2(&self, state: u16, symbol: u16) -> u16 {
        let st = state as usize;
        if st < self.dense.states {
            let sym = symbol as usize;
            return if sym < self.dense.stride {
                // SAFETY: `st < self.dense.states` 且 `sym < self.dense.stride`。
                unsafe { *self.dense.data.get_unchecked(st * self.dense.stride + sym) }
            } else {
                0
            };
        }
        let rel = st - self.dense.states;
        if rel + 1 < self.sparse.starts.len() {
            // SAFETY: `rel + 1 < self.sparse.starts.len()`，尾部有 16 个哨兵，且已确认 AVX2。
            unsafe {
                let a = *self.sparse.starts.get_unchecked(rel) as usize;
                let b = *self.sparse.starts.get_unchecked(rel + 1) as usize;
                if let Some(off) =
                    hw::find_u16_sorted_padded_avx2(self.sparse.syms.as_ptr().add(a), b - a, symbol)
                {
                    return *self.sparse.vals.get_unchecked(a + off);
                }
            }
            return 0;
        }
        self.lookup_entries_fallback(st, symbol)
    }

    /// AVX2 内联版 `fast_action`。
    ///
    /// # Safety
    /// 调用方必须已确认当前 CPU 支持 AVX2。
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) unsafe fn fast_action_avx2(&self, state: u16, symbol: u16) -> u64 {
        if symbol == SYM_ERROR || symbol == SYM_ERROR_REPEAT {
            return FA_EMPTY;
        }
        // SAFETY: 调用方已确认 AVX2。
        let idx = unsafe { self.lookup_avx2(state, symbol) } as usize;
        if idx < self.fast.fast_actions.len() {
            // SAFETY: `idx < self.fast.fast_actions.len()`。
            unsafe { *self.fast.fast_actions.get_unchecked(idx) }
        } else {
            FA_EMPTY
        }
    }

    /// AVX2 内联版非终结符 Goto / 终结符 Shift 后继状态查询。
    ///
    /// # Safety
    /// 调用方必须已确认当前 CPU 支持 AVX2。
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) unsafe fn next_state_avx2(&self, state: u16, symbol: u16) -> u16 {
        if symbol == SYM_ERROR || symbol == SYM_ERROR_REPEAT {
            return 0;
        }
        // SAFETY: 调用方已确认 AVX2。
        let idx = unsafe { self.lookup_avx2(state, symbol) };
        if (symbol as u32) < self.token_count {
            if let Some(Action::Shift {
                state: s, extra, ..
            }) = self.actions_at(idx).last()
            {
                return if *extra { state } else { *s };
            }
            0
        } else {
            idx
        }
    }

    /// AVX2 内联版 `has_actions`。
    ///
    /// # Safety
    /// 调用方必须已确认当前 CPU 支持 AVX2。
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) unsafe fn has_actions_avx2(&self, state: u16, symbol: u16) -> bool {
        // SAFETY: 调用方已确认 AVX2。
        unsafe { self.lookup_avx2(state, symbol) != 0 }
    }

    #[inline(always)]
    pub(crate) fn fast_action(&self, state: u16, symbol: u16) -> u64 {
        if symbol == SYM_ERROR || symbol == SYM_ERROR_REPEAT {
            return FA_EMPTY;
        }
        let idx = self.lookup(state, symbol) as usize;
        if idx < self.fast.fast_actions.len() {
            // SAFETY: `idx < self.fast.fast_actions.len()`。
            unsafe { *self.fast.fast_actions.get_unchecked(idx) }
        } else {
            FA_EMPTY
        }
    }

    #[inline(always)]
    pub(crate) fn leaf_flags_fast(&self, sym: u16) -> u8 {
        if (sym as usize) < self.fast.leaf_flags.len() {
            // SAFETY: `sym < self.fast.leaf_flags.len()`。
            unsafe { *self.fast.leaf_flags.get_unchecked(sym as usize) }
        } else if sym == SYM_ERROR {
            3
        } else if sym == SYM_ERROR_REPEAT {
            0
        } else {
            (self.meta(sym) & 3) | if sym == 0 { crate::tree::F_EXTRA } else { 0 }
        }
    }

    #[inline(always)]
    pub(crate) fn node_flags_fast(&self, sym: u16) -> u8 {
        if (sym as usize) < self.fast.node_flags.len() {
            // SAFETY: `sym < self.fast.node_flags.len()`。
            unsafe { *self.fast.node_flags.get_unchecked(sym as usize) }
        } else if sym == SYM_ERROR {
            3
        } else {
            0
        }
    }

    #[inline(always)]
    pub fn has_actions(&self, state: u16, symbol: u16) -> bool {
        self.lookup(state, symbol) != 0
    }
    #[inline(always)]
    pub(crate) fn actions_at(&self, idx: u16) -> &[Action] {
        let idx = idx as usize;
        if idx == 0 {
            return &[];
        }
        match self.actions.get(idx) {
            Some(Action::Header(n)) => {
                // SAFETY: `validate()` 已保证 `idx + 1 + *n <= self.actions.len()`，防御性 min 兜底未校验表。
                let end = (idx + 1 + *n as usize).min(self.actions.len());
                &self.actions[idx + 1..end]
            }
            _ => &[],
        }
    }
    /// 遍历某解析状态下所有非 EOF 终结符的动作切片（兼容稠密直查表与稀疏表）。
    pub(crate) fn for_each_token_actions(&self, state: u16, mut f: impl FnMut(&[Action])) {
        let st = state as usize;
        if st < self.dense.states {
            let row = &self.dense.data[st * self.dense.stride..];
            let tc = (self.token_count as usize).min(self.dense.stride);
            if tc > 1 {
                for &idx in &row[1..tc] {
                    if idx != 0 {
                        f(self.actions_at(idx));
                    }
                }
            }
            return;
        }
        let rel = st - self.dense.states;
        if rel + 1 < self.sparse.starts.len() {
            let a = self.sparse.starts[rel] as usize;
            let b = self.sparse.starts[rel + 1] as usize;
            for i in a..b {
                let sym = self.sparse.syms[i];
                if sym == 0 || sym as u32 >= self.token_count {
                    continue;
                }
                f(self.actions_at(self.sparse.vals[i]));
            }
            return;
        }
        let (s, e) = (
            self.state_start[st] as usize,
            self.state_start[st + 1] as usize,
        );
        for &ent in &self.entries[s..e] {
            let sym = (ent >> 16) as u16;
            if sym == 0 || sym as u32 >= self.token_count {
                continue;
            }
            f(self.actions_at((ent & 0xFFFF) as u16));
        }
    }
    /// 官方 `ts_language_table_entry`：错误符号没有动作。
    #[inline]
    pub fn actions_for(&self, state: u16, symbol: u16) -> &[Action] {
        if symbol == SYM_ERROR || symbol == SYM_ERROR_REPEAT {
            return &[];
        }
        self.actions_at(self.lookup(state, symbol))
    }
    pub fn has_reduce_action(&self, state: u16, symbol: u16) -> bool {
        matches!(
            self.actions_for(state, symbol).first(),
            Some(Action::Reduce { .. })
        )
    }
    pub fn next_state(&self, state: u16, symbol: u16) -> u16 {
        if symbol == SYM_ERROR || symbol == SYM_ERROR_REPEAT {
            return 0;
        }
        if (symbol as u32) < self.token_count {
            if let Some(Action::Shift {
                state: s, extra, ..
            }) = self.actions_for(state, symbol).last()
            {
                return if *extra { state } else { *s };
            }
            0
        } else {
            self.lookup(state, symbol)
        }
    }
    /// 官方 `ts_language_is_reserved_word`。
    pub fn is_reserved(&self, state: u16, sym: u16) -> bool {
        let id = self.reserved_set.get(state as usize).copied().unwrap_or(0) as usize;
        if id == 0 || self.max_reserved == 0 {
            return false;
        }
        let m = self.max_reserved as usize;
        let row = self.reserved_words.get(id * m..(id + 1) * m).unwrap_or(&[]);
        for &w in row {
            if w == sym {
                return true;
            }
            if w == 0 {
                break;
            }
        }
        false
    }
    /// 解析状态对应的外部词法状态（没有外部记号返回 0）。
    #[inline]
    pub fn ext_state(&self, parse_state: u16) -> u16 {
        self.lex_ext.get(parse_state as usize).copied().unwrap_or(0)
    }
    /// 某个外部词法状态下各外部记号是否有效。
    pub fn ext_valid_row(&self, ext_state: u16) -> &[bool] {
        let ec = self.external_token_count as usize;
        self.ext_valid
            .get(ext_state as usize * ec..(ext_state as usize + 1) * ec)
            .unwrap_or(&[])
    }
    pub fn visible(&self, sym: u16) -> bool {
        self.meta(sym) & 1 != 0
    }
    pub fn named(&self, sym: u16) -> bool {
        self.meta(sym) & 2 != 0
    }
    fn meta(&self, sym: u16) -> u8 {
        match sym {
            SYM_ERROR => 3,
            SYM_ERROR_REPEAT => 0,
            _ => self.symbol_metadata.get(sym as usize).copied().unwrap_or(0),
        }
    }
    pub fn symbol_name(&self, sym: u16) -> &str {
        match sym {
            SYM_ERROR => "ERROR",
            SYM_ERROR_REPEAT => "_error_repeat",
            _ => self
                .symbol_names
                .get(sym as usize)
                .map(|s| s.as_str())
                .unwrap_or("?"),
        }
    }
    pub fn public_symbol(&self, sym: u16) -> u16 {
        self.public_symbol_map
            .get(sym as usize)
            .copied()
            .unwrap_or(sym)
    }
    pub fn field_name(&self, id: u16) -> &str {
        self.field_names
            .get(id as usize)
            .map(|s| s.as_str())
            .unwrap_or("")
    }
    pub fn alias_sequence(&self, prod: u16) -> Option<&[u16]> {
        if prod == 0 {
            return None;
        }
        let m = self.max_alias_sequence_length as usize;
        let a = prod as usize * m;
        self.alias_sequences.get(a..a + m)
    }

    // ---- 二进制序列化 ----
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        w.0.extend_from_slice(b"PSLG2\0\0\0");
        w.str(&self.name);
        for v in [
            self.abi_version,
            self.symbol_count,
            self.alias_count,
            self.token_count,
            self.external_token_count,
            self.state_count,
            self.large_state_count,
            self.production_id_count,
            self.field_count,
            self.max_alias_sequence_length,
            self.keyword_capture_token as u32,
        ] {
            w.u32(v);
        }
        w.strs(&self.symbol_names);
        w.u16s(&self.public_symbol_map);
        w.bytes(&self.symbol_metadata);
        w.strs(&self.field_names);
        w.u32(self.field_map_slices.len() as u32);
        for (a, b) in &self.field_map_slices {
            w.u16(*a);
            w.u16(*b);
        }
        w.u32(self.field_map_entries.len() as u32);
        for (f, i, inh) in &self.field_map_entries {
            w.u16(*f);
            w.0.push(*i);
            w.0.push(*inh as u8);
        }
        w.u16s(&self.alias_sequences);
        w.u16s(&self.non_terminal_alias_map);
        w.u16s(&self.primary_state_ids);
        w.u16s(&self.lex_modes);
        w.bytes(&self.reserved_set);
        w.u16s(&self.reserved_words);
        w.u32(self.max_reserved);
        if self.dense.stripped {
            let ds = self.dense.states;
            let stride = self.dense.stride;
            let sc = self.state_count as usize;
            let mut prefix_len = 0u32;
            w.u32((sc + 1) as u32);
            w.u32(0);
            for s in 0..ds {
                let row = &self.dense.data[s * stride..(s + 1) * stride];
                prefix_len += row.iter().filter(|&&v| v != 0).count() as u32;
                w.u32(prefix_len);
            }
            let sparse_total = *self.sparse.starts.last().unwrap_or(&0);
            for &off in self.sparse.starts.iter().skip(1) {
                w.u32(off + prefix_len);
            }
            w.u32(prefix_len + sparse_total);
            for s in 0..ds {
                let row = &self.dense.data[s * stride..(s + 1) * stride];
                for (sym, &val) in row.iter().enumerate() {
                    if val != 0 {
                        w.u32(((sym as u32) << 16) | val as u32);
                    }
                }
            }
            for i in 0..sparse_total as usize {
                w.u32(((self.sparse.syms[i] as u32) << 16) | self.sparse.vals[i] as u32);
            }
        } else {
            w.u32s(&self.state_start);
            w.u32s(&self.entries);
        }
        w.u32(self.actions.len() as u32);
        for a in &self.actions {
            let (t, f, p): (u8, u8, [u16; 4]) = match *a {
                Action::Header(n) => (0, 0, [n, 0, 0, 0]),
                Action::Shift {
                    state,
                    extra,
                    repetition,
                } => (1, extra as u8 | (repetition as u8) << 1, [state, 0, 0, 0]),
                Action::Reduce {
                    symbol,
                    count,
                    dprec,
                    prod,
                } => (2, 0, [symbol, count, dprec as u16, prod]),
                Action::Accept => (3, 0, [0; 4]),
                Action::Recover => (4, 0, [0; 4]),
            };
            w.0.push(t);
            w.0.push(f);
            for x in p {
                w.u16(x);
            }
        }
        for t in [&self.lex, &self.keyword_lex] {
            w.u32s(&t.starts);
            w.u32(t.segs.len() as u32);
            for s in &t.segs {
                w.u32(s.lo);
                w.u16(s.accept);
                w.u16(s.target());
                w.0.push(s.kind());
            }
        }
        // 外部扫描器相关的尾部分段（旧表没有）
        w.u16s(&self.lex_ext);
        w.u16s(&self.ext_symbol_map);
        w.bytes(&self.ext_valid.iter().map(|b| *b as u8).collect::<Vec<_>>());
        w.0
    }

    /// 运行时专用加载：直接从原始字节流单遍校验并填充稠密与 SoA 稀疏加速表，
    /// 彻底跳过 `entries`/`state_start` 临时 `Vec<u32>` 分配，降低峰值 RSS 与冷加载延迟。
    pub(crate) fn from_bytes_runtime(b: &[u8]) -> Result<Language, String> {
        Self::from_bytes_impl(b, true)
    }

    pub fn from_bytes(b: &[u8]) -> Result<Language, String> {
        Self::from_bytes_impl(b, false)
    }

    fn from_bytes_impl(b: &[u8], strip_entries: bool) -> Result<Language, String> {
        let mut r = R { b, p: 0 };
        if b.len() < 8 || &b[..8] != b"PSLG2\0\0\0" {
            return Err("语法表魔数不符".into());
        }
        r.p = 8;
        let mut l = Language {
            name: r.str()?,
            ..Default::default()
        };
        l.abi_version = r.u32()?;
        l.symbol_count = r.u32()?;
        l.alias_count = r.u32()?;
        l.token_count = r.u32()?;
        l.external_token_count = r.u32()?;
        l.state_count = r.u32()?;
        l.large_state_count = r.u32()?;
        l.production_id_count = r.u32()?;
        l.field_count = r.u32()?;
        l.max_alias_sequence_length = r.u32()?;
        l.keyword_capture_token = u16::try_from(r.u32()?).map_err(|_| "关键字捕获符号越界")?;
        l.symbol_names = r.strs()?;
        l.public_symbol_map = r.u16s()?;
        l.symbol_metadata = r.bytes()?;
        l.field_names = r.strs()?;
        let n = r.u32()? as usize;
        let bytes = r.take(n.checked_mul(4).ok_or("长度溢出")?)?;
        l.field_map_slices.reserve(n);
        for c in bytes.as_chunks::<4>().0 {
            l.field_map_slices.push((
                u16::from_le_bytes([c[0], c[1]]),
                u16::from_le_bytes([c[2], c[3]]),
            ));
        }
        let n = r.u32()? as usize;
        let bytes = r.take(n.checked_mul(4).ok_or("长度溢出")?)?;
        l.field_map_entries.reserve(n);
        for c in bytes.as_chunks::<4>().0 {
            l.field_map_entries
                .push((u16::from_le_bytes([c[0], c[1]]), c[2], c[3] != 0));
        }
        l.alias_sequences = r.u16s()?;
        l.non_terminal_alias_map = r.u16s()?;
        l.primary_state_ids = r.u16s()?;
        l.lex_modes = r.u16s()?;
        l.reserved_set = r.bytes()?;
        l.reserved_words = r.u16s()?;
        l.max_reserved = r.u32()?;
        let ss_n = r.u32()? as usize;
        let ss_bytes = r.take(ss_n.checked_mul(4).ok_or("长度溢出")?)?;
        let ent_n = r.u32()? as usize;
        let ent_bytes = r.take(ent_n.checked_mul(4).ok_or("长度溢出")?)?;
        if !strip_entries {
            l.state_start = hw::decode_le_u32_vec(ss_bytes, ss_n);
            l.entries = hw::decode_le_u32_vec(ent_bytes, ent_n);
        }
        let n = r.u32()? as usize;
        let bytes = r.take(n.checked_mul(10).ok_or("长度溢出")?)?;
        l.actions.reserve(n);
        for c in bytes.as_chunks::<10>().0 {
            let t = c[0];
            let f = c[1];
            let p0 = u16::from_le_bytes([c[2], c[3]]);
            let p1 = u16::from_le_bytes([c[4], c[5]]);
            let p2 = u16::from_le_bytes([c[6], c[7]]);
            let p3 = u16::from_le_bytes([c[8], c[9]]);
            l.actions.push(match t {
                0 => Action::Header(p0),
                1 => Action::Shift {
                    state: p0,
                    extra: f & 1 != 0,
                    repetition: f & 2 != 0,
                },
                2 => Action::Reduce {
                    symbol: p0,
                    count: p1,
                    dprec: p2 as i16,
                    prod: p3,
                },
                3 => Action::Accept,
                4 => Action::Recover,
                _ => return Err("未知动作类型".into()),
            });
        }
        for k in 0..2 {
            let starts = r.u32s()?;
            let n = r.u32()? as usize;
            let bytes = r.take(n.checked_mul(9).ok_or("长度溢出")?)?;
            let mut segs = Vec::with_capacity(n);
            for c in bytes.as_chunks::<9>().0 {
                let lo = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                let accept = u16::from_le_bytes([c[4], c[5]]);
                let target = u16::from_le_bytes([c[6], c[7]]);
                let kind = c[8];
                if target > 0x3FFF || kind > 2 {
                    return Err("词法段越界".into());
                }
                segs.push(Seg::new(lo, accept, kind, target));
            }
            let t = LexTable {
                starts,
                segs,
                accel: LexAccel::default(),
            };
            if k == 0 { l.lex = t } else { l.keyword_lex = t }
        }
        if r.p < b.len() {
            l.lex_ext = r.u16s()?;
            l.ext_symbol_map = r.u16s()?;
            l.ext_valid = r.bytes()?.into_iter().map(|x| x != 0).collect();
        }
        if r.p != b.len() {
            return Err("语法表尾部有多余字节".into());
        }
        let total = l.validate_meta_and_actions()?;
        if strip_entries {
            l.validate_and_build_tables_streaming(ss_bytes, ss_n, ent_bytes, ent_n, total)?;
            l.build_non_table_accel();
        } else {
            l.validate_entries(total)?;
            l.build_accel();
        }
        Ok(l)
    }

    /// 零拷贝流式校验 `state_start`/`entries` 并直接填充 `dense` 与 `sparse`（不分配中间 `Vec<u32>`）。
    fn validate_and_build_tables_streaming(
        &mut self,
        ss_bytes: &[u8],
        ss_n: usize,
        ent_bytes: &[u8],
        ent_n: usize,
        total: usize,
    ) -> Result<(), String> {
        let sc = self.state_count as usize;
        if ss_n != sc + 1 {
            return Err("状态表长度不符".into());
        }
        let ss_chunks = ss_bytes.as_chunks::<4>().0;
        let ent_chunks = ent_bytes.as_chunks::<4>().0;
        let read_ss = |idx: usize| -> usize { u32::from_le_bytes(ss_chunks[idx]) as usize };

        let mut prev_off = read_ss(0);
        for idx in 1..=sc {
            let cur = read_ss(idx);
            if cur < prev_off {
                return Err("状态偏移不单调".into());
            }
            prev_off = cur;
        }
        if prev_off > ent_n {
            return Err("状态偏移不单调".into());
        }

        let stride = total;
        let cap_states = DENSE_U16_BUDGET / stride.max(1);
        let dense_states = if stride == 0 { 0 } else { sc.min(cap_states) };

        let mut dense_data = if dense_states > 0 {
            vec![0u16; dense_states * stride]
        } else {
            Vec::new()
        };
        let sparse_states = sc.saturating_sub(dense_states);
        let sparse_total = if sparse_states > 0 {
            read_ss(sc) - read_ss(dense_states)
        } else {
            0
        };
        let mut sp_starts = if sparse_states > 0 {
            Vec::with_capacity(sparse_states + 1)
        } else {
            Vec::new()
        };
        let mut sp_syms = if sparse_states > 0 {
            Vec::with_capacity(sparse_total + 16)
        } else {
            Vec::new()
        };
        let mut sp_vals = if sparse_states > 0 {
            Vec::with_capacity(sparse_total)
        } else {
            Vec::new()
        };

        for s in 0..sc {
            let a = read_ss(s);
            let b = read_ss(s + 1);
            if s >= dense_states {
                sp_starts.push(sp_syms.len() as u32);
            }
            let mut prev_sym: Option<usize> = None;
            let dense_row = if s < dense_states {
                Some(&mut dense_data[s * stride..(s + 1) * stride])
            } else {
                None
            };
            // 先拿行切片指针避免在循环中重复切分
            let mut row_opt = dense_row;
            for chunk in &ent_chunks[a..b] {
                let ent = u32::from_le_bytes(*chunk);
                let sym = (ent >> 16) as usize;
                let val = (ent & 0xFFFF) as usize;
                if sym >= total || val == 0 {
                    return Err("状态表项符号或值无效".into());
                }
                if let Some(ps) = prev_sym
                    && sym <= ps
                {
                    return Err("状态表项未严格升序".into());
                }
                prev_sym = Some(sym);
                if (sym as u32) < self.token_count {
                    if !matches!(self.actions.get(val), Some(Action::Header(_))) {
                        return Err("终结符动作下标无效".into());
                    }
                } else if val >= sc {
                    return Err("非终结符 Goto 状态越界".into());
                }
                if let Some(row) = row_opt.as_deref_mut() {
                    row[sym] = val as u16;
                } else {
                    sp_syms.push(sym as u16);
                    sp_vals.push(val as u16);
                }
            }
        }
        if sparse_states > 0 {
            sp_starts.push(sp_syms.len() as u32);
            sp_syms.resize(sp_syms.len() + 16, u16::MAX);
        }
        self.dense = DenseTable {
            states: dense_states,
            stride,
            stripped: true,
            data: dense_data,
        };
        self.sparse = SparseEntries {
            starts: sp_starts,
            syms: sp_syms,
            vals: sp_vals,
        };
        Ok(())
    }

    fn validate_entries(&self, total: usize) -> Result<(), String> {
        let sc = self.state_count as usize;
        if self.state_start.len() != sc + 1 {
            return Err("状态表长度不符".into());
        }
        if self.state_start.windows(2).any(|w| w[0] > w[1])
            || *self.state_start.last().unwrap() as usize > self.entries.len()
        {
            return Err("状态偏移不单调".into());
        }
        for s in 0..sc {
            let (a, b) = (
                self.state_start[s] as usize,
                self.state_start[s + 1] as usize,
            );
            let mut prev_sym: Option<usize> = None;
            for &ent in &self.entries[a..b] {
                let sym = (ent >> 16) as usize;
                let val = (ent & 0xFFFF) as usize;
                if sym >= total || val == 0 {
                    return Err("状态表项符号或值无效".into());
                }
                if let Some(ps) = prev_sym
                    && sym <= ps
                {
                    return Err("状态表项未严格升序".into());
                }
                prev_sym = Some(sym);
                if (sym as u32) < self.token_count {
                    if !matches!(self.actions.get(val), Some(Action::Header(_))) {
                        return Err("终结符动作下标无效".into());
                    }
                } else if val >= sc {
                    return Err("非终结符 Goto 状态越界".into());
                }
            }
        }
        Ok(())
    }

    /// 加载后的一致性检查（除 `state_start`/`entries` 外的所有段），返回 `symbol_count + alias_count`。
    fn validate_meta_and_actions(&self) -> Result<usize, String> {
        let sc = self.state_count as usize;
        if sc < 2 || sc > u16::MAX as usize + 1 {
            return Err("解析状态数量无效".into());
        }
        if self.token_count > self.symbol_count || self.large_state_count > self.state_count {
            return Err("语法表计数字段无效".into());
        }
        let total_u32 = self
            .symbol_count
            .checked_add(self.alias_count)
            .filter(|&t| t <= SYM_ERROR_REPEAT as u32)
            .ok_or("符号计数溢出")?;
        let total = total_u32 as usize;
        if self.lex_modes.len() != sc || self.reserved_set.len() != sc {
            return Err("状态表长度不符".into());
        }
        if self.symbol_names.len() < total
            || self.symbol_metadata.len() < total
            || self.public_symbol_map.len() < total
        {
            return Err("符号表长度不符".into());
        }
        if self.field_names.len() <= self.field_count as usize && self.field_count > 0 {
            return Err("字段名表长度不符".into());
        }
        for &(s, len) in &self.field_map_slices {
            if s as usize + len as usize > self.field_map_entries.len() {
                return Err("字段映射切片越界".into());
            }
        }
        for &(f, _, _) in &self.field_map_entries {
            if f as u32 > self.field_count {
                return Err("字段编号越界".into());
            }
        }
        if self.max_alias_sequence_length > 0 && !self.alias_sequences.is_empty() {
            let m = self.max_alias_sequence_length as usize;
            if !self.alias_sequences.len().is_multiple_of(m)
                || self.alias_sequences.iter().any(|&a| a as usize >= total)
            {
                return Err("别名序列越界".into());
            }
        }
        if self.max_reserved > 0 {
            let m = self.max_reserved as usize;
            if !self.reserved_words.len().is_multiple_of(m) {
                return Err("保留字表长度不对齐".into());
            }
            let rows = self.reserved_words.len() / m;
            if self
                .reserved_set
                .iter()
                .any(|&id| id != 0 && id as usize >= rows)
            {
                return Err("保留字集编号越界".into());
            }
        }
        let ec = self.external_token_count as usize;
        if ec > 0 {
            if self.lex_ext.len() != sc
                || self.ext_symbol_map.len() != ec
                || !self.ext_valid.len().is_multiple_of(ec)
            {
                return Err("外部扫描器表长度不符".into());
            }
            if self
                .ext_symbol_map
                .iter()
                .any(|&s| s as u32 >= self.token_count)
            {
                return Err("外部扫描器符号越界".into());
            }
            let rows = self.ext_valid.len() / ec;
            if self.lex_ext.iter().any(|&x| x != 0 && x as usize >= rows) {
                return Err("外部词法状态越界".into());
            }
        }
        let mut i = 0usize;
        while i < self.actions.len() {
            match self.actions[i] {
                Action::Header(n) => {
                    let end = i + 1 + n as usize;
                    if end > self.actions.len() {
                        return Err("动作表越界".into());
                    }
                    for act in &self.actions[i + 1..end] {
                        match *act {
                            Action::Header(_) => return Err("动作体内嵌套头节点".into()),
                            Action::Shift { state, extra, .. } => {
                                if !extra && state as usize >= sc {
                                    return Err("Shift 目标状态越界".into());
                                }
                            }
                            Action::Reduce { symbol, prod, .. } => {
                                if (symbol as u32) < self.token_count
                                    || symbol as usize >= total
                                    || prod as u32 >= self.production_id_count.max(1)
                                {
                                    return Err("Reduce 目标越界".into());
                                }
                            }
                            Action::Accept | Action::Recover => {}
                        }
                    }
                    i = end;
                }
                _ => return Err("动作表缺少头节点".into()),
            }
        }
        for (idx, t) in [&self.lex, &self.keyword_lex].iter().enumerate() {
            if t.starts.is_empty() && t.segs.is_empty() {
                if idx == 0 {
                    return Err("缺少主词法表".into());
                }
                continue;
            }
            if t.starts.len() < 2
                || t.starts.windows(2).any(|w| w[0] > w[1])
                || *t.starts.last().unwrap() as usize != t.segs.len()
            {
                return Err("词法表偏移不符".into());
            }
            let lsc = t.state_count();
            if lsc > u16::MAX as usize {
                return Err("词法状态数量越界".into());
            }
            for ls in 0..lsc {
                let (a, b) = (t.starts[ls] as usize, t.starts[ls + 1] as usize);
                let mut prev_lo: Option<u32> = None;
                for seg in &t.segs[a..b] {
                    if let Some(pl) = prev_lo
                        && seg.lo <= pl
                    {
                        return Err("词法段区间未严格递增".into());
                    }
                    prev_lo = Some(seg.lo);
                    if seg.accept != NO_SYM && seg.accept as u32 >= self.token_count {
                        return Err("词法段接受符号越界".into());
                    }
                    if seg.kind() > 2 || (seg.kind() != 0 && seg.target() as usize >= lsc) {
                        return Err("词法段转移目标越界".into());
                    }
                }
            }
        }
        let main_lex_sc = self.lex.state_count();
        if self
            .lex_modes
            .iter()
            .any(|&m| m != 0xFFFF && m as usize >= main_lex_sc)
        {
            return Err("词法模式状态越界".into());
        }
        if self.keyword_capture_token != 0
            && (self.keyword_capture_token as u32 >= self.token_count
                || self.keyword_lex.state_count() == 0)
        {
            return Err("关键字捕获配置无效".into());
        }
        Ok(total)
    }
}

struct W(Vec<u8>);
impl W {
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    fn strs(&mut self, v: &[String]) {
        self.u32(v.len() as u32);
        for s in v {
            self.str(s);
        }
    }
    fn u16s(&mut self, v: &[u16]) {
        self.u32(v.len() as u32);
        for x in v {
            self.u16(*x);
        }
    }
    fn u32s(&mut self, v: &[u32]) {
        self.u32(v.len() as u32);
        for x in v {
            self.u32(*x);
        }
    }
}

struct R<'a> {
    b: &'a [u8],
    p: usize,
}
impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let e = self
            .p
            .checked_add(n)
            .filter(|e| *e <= self.b.len())
            .ok_or("语法表被截断")?;
        let s = &self.b[self.p..e];
        self.p = e;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, String> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn bytes(&mut self) -> Result<Vec<u8>, String> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn str(&mut self) -> Result<String, String> {
        String::from_utf8(self.bytes()?).map_err(|e| e.to_string())
    }
    fn strs(&mut self) -> Result<Vec<String>, String> {
        let n = self.u32()? as usize;
        let max_items = (self.b.len() - self.p) / 4;
        if n > max_items {
            return Err("字符串计数越界".into());
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.str()?);
        }
        Ok(out)
    }
    fn u16s(&mut self) -> Result<Vec<u16>, String> {
        let n = self.u32()? as usize;
        let s = self.take(n.checked_mul(2).ok_or("长度溢出")?)?;
        Ok(hw::decode_le_u16_vec(s, n))
    }
    fn u32s(&mut self) -> Result<Vec<u32>, String> {
        let n = self.u32()? as usize;
        let s = self.take(n.checked_mul(4).ok_or("长度溢出")?)?;
        Ok(hw::decode_le_u32_vec(s, n))
    }
}
