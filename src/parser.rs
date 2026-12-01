//! GLR 解析主循环（对应官方 `parser.c`）+ Elkhound 单版本确定性 LR(1) 紧致快路径。

use crate::Limits;
use crate::accel::{
    FA_ACCEPT, FA_EMPTY, FA_MULTI, FA_RECOVER, FA_REDUCE, FA_SHIFT, KwLookup, fa_multi_len,
    fa_multi_start, fa_reduce_count, fa_reduce_dprec, fa_reduce_prod, fa_reduce_symbol,
    fa_shift_extra, fa_shift_rep, fa_shift_state, fa_tag,
};
use crate::compact::{MIN_TRIGGER, ST_MIN_TRIGGER};
use crate::lexer::Lexer;
use crate::scanner::{AnyScanner, ScanLexer};
use crate::stack::{ERROR_STATE, Stack, Status};
use crate::table::{Action, Language, LexTable, SYM_ERROR};
use crate::tree::{Arena, F_EXTRA, F_KEYWORD, F_NAMED, F_VISIBLE, Len, NONE};

/// # Safety
/// 当 `USE_AVX2 == true` 时，调用方必须在已验证当前 CPU 支持 AVX2 的上下文中执行。
#[inline(always)]
unsafe fn lex_run<const USE_AVX2: bool>(lexer: &mut Lexer<'_>, t: &LexTable, mode: u16) -> bool {
    #[cfg(target_arch = "x86_64")]
    if USE_AVX2 {
        // SAFETY: 由调用方契约保证 CPU 支持 AVX2。
        return unsafe { lexer.run_avx2(t, mode) };
    }
    lexer.run(t, mode)
}

/// # Safety
/// 同 [`lex_run`]。
#[inline(always)]
unsafe fn lang_fast_action<const USE_AVX2: bool>(lang: &Language, state: u16, sym: u16) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if USE_AVX2 {
        // SAFETY: 由调用方契约保证 CPU 支持 AVX2。
        return unsafe { lang.fast_action_avx2(state, sym) };
    }
    lang.fast_action(state, sym)
}

/// # Safety
/// 同 [`lex_run`]。
#[inline(always)]
unsafe fn lang_next_state<const USE_AVX2: bool>(lang: &Language, state: u16, sym: u16) -> u16 {
    #[cfg(target_arch = "x86_64")]
    if USE_AVX2 {
        // SAFETY: 由调用方契约保证 CPU 支持 AVX2。
        return unsafe { lang.next_state_avx2(state, sym) };
    }
    lang.next_state(state, sym)
}

/// # Safety
/// 同 [`lex_run`]。
#[inline(always)]
unsafe fn lang_has_actions<const USE_AVX2: bool>(lang: &Language, state: u16, sym: u16) -> bool {
    #[cfg(target_arch = "x86_64")]
    if USE_AVX2 {
        // SAFETY: 由调用方契约保证 CPU 支持 AVX2。
        return unsafe { lang.has_actions_avx2(state, sym) };
    }
    lang.has_actions(state, sym)
}

pub const MAX_VERSION_COUNT: usize = 6;
pub const MAX_VERSION_COUNT_OVERFLOW: usize = 4;
pub const MAX_SUMMARY_DEPTH: u32 = 16;

pub struct Parser<'a> {
    pub lang: &'a Language,
    pub a: Arena,
    pub st: Stack,
    pub lexer: Lexer<'a>,
    pub finished: u32,
    pub accept_count: u32,
    pub limits: Limits,
    pub steps: u64,
    pub step_limit: u64,
    deadline: Option<std::time::Instant>,
    clock_ticks: u8,
    pub aborted: bool,
    pub live_after: usize,
    pub live_st_after: usize,
    scanner: Option<Box<AnyScanner>>,
    scanner_synced_ext: u32,
    #[cfg(test)]
    force_deser: bool,
    ext_buf: Vec<u8>,
    scratch_trees: Vec<u32>,
}

pub struct ReduceAction {
    pub symbol: u16,
    pub count: u16,
    pub dprec: i16,
    pub prod: u16,
}

impl<'a> Parser<'a> {
    pub fn try_new(lang: &'a Language, input: &'a [u8], limits: Limits) -> Option<Self> {
        let scanner = if lang.external_token_count > 0 {
            Some(crate::scanner::create_any(&lang.name)?)
        } else {
            None
        };
        Some(Self::with_scanner(lang, input, limits, scanner, false))
    }

    pub fn new(lang: &'a Language, input: &'a [u8], limits: Limits) -> Self {
        let scanner = if lang.external_token_count > 0 {
            crate::scanner::create_any(&lang.name)
        } else {
            None
        };
        let no_scanner = lang.external_token_count > 0 && scanner.is_none();
        Self::with_scanner(lang, input, limits, scanner, no_scanner)
    }

    fn with_scanner(
        lang: &'a Language,
        input: &'a [u8],
        limits: Limits,
        scanner: Option<Box<AnyScanner>>,
        no_scanner: bool,
    ) -> Self {
        let pre_abort = no_scanner
            || limits.max_nodes == 0
            || limits.max_versions == 0
            || input.len() >= u32::MAX as usize / 2;
        let mut a = Arena::default();
        if !pre_abort {
            // 适度预留容量，避免超大输入或短预算请求在进入主循环前分配过多内存。
            let guess = (input.len() / 8 + 64).min(limits.max_nodes).min(32_768);
            a.nodes.reserve_exact(guess);
            a.kids.reserve_exact(guess);
        }
        let deadline = if limits.max_millis > 0 {
            std::time::Instant::now()
                .checked_add(std::time::Duration::from_millis(limits.max_millis))
        } else {
            None
        };
        let mut lexer = Lexer::new(input);
        lexer.set_deadline(deadline);
        Parser {
            lang,
            a,
            st: Stack::new(),
            lexer,
            finished: NONE,
            accept_count: 0,
            limits,
            steps: 0,
            step_limit: if limits.max_steps > 0 {
                limits.max_steps
            } else {
                (input.len() as u64)
                    .saturating_mul(400)
                    .saturating_add(200_000)
            },
            deadline,
            clock_ticks: 0,
            aborted: pre_abort,
            live_after: 0,
            live_st_after: 0,
            scanner,
            scanner_synced_ext: NONE,
            #[cfg(test)]
            force_deser: false,
            ext_buf: Vec::new(),
            scratch_trees: Vec::with_capacity(32),
        }
    }

    /// 立即核对协作式时间预算（仅用于低频检查点）。
    #[inline]
    pub fn check_timeout_now(&mut self) -> bool {
        if self.lexer.timed_out {
            self.aborted = true;
            return true;
        }
        if let Some(dl) = self.deadline
            && std::time::Instant::now() >= dl
        {
            self.lexer.timed_out = true;
            self.aborted = true;
            return true;
        }
        false
    }

    /// 超出任何一项资源上限就标记中止。
    #[inline(always)]
    pub fn over_budget(&mut self) -> bool {
        if self.lexer.timed_out
            || self.steps > self.step_limit
            || self.a.nodes.len() > self.limits.max_nodes
            || self.a.nodes.len() >= (1 << 30)
            || self.a.kids.len() > self.limits.max_nodes.saturating_mul(8)
            || self.a.kids.len() >= (1 << 30)
            || self.a.cold.len() >= (1 << 25)
            || self.st.nodes.len() > self.limits.max_nodes.saturating_mul(2)
            || self.st.nodes.len() >= (1 << 30)
            || self.a.ext_total > (64 << 20)
        {
            self.aborted = true;
            return true;
        }
        self.clock_ticks = self.clock_ticks.wrapping_add(1);
        if self.clock_ticks == 0 && self.deadline.is_some() {
            return self.check_timeout_now();
        }
        self.aborted
    }

    /// 官方 `ts_parser__lex`。返回 NONE 表示非终结符 extra 之后不需要前瞻。
    #[inline]
    fn lex(&mut self, version: usize, parse_state: u16) -> u32 {
        // SAFETY: `USE_AVX2 == false` 无硬件前置要求。
        unsafe { self.lex_impl::<false>(version, parse_state) }
    }

    /// # Safety
    /// 当 `USE_AVX2 == true` 时，调用方必须已确认当前 CPU 支持 AVX2。
    #[inline(always)]
    unsafe fn lex_impl<const USE_AVX2: bool>(&mut self, version: usize, parse_state: u16) -> u32 {
        let lang = self.lang;
        let mut mode = lang.lex_modes[parse_state as usize];
        if mode == 0xFFFF {
            return NONE;
        }
        let start = self.st.position(version);
        let mut error_mode = parse_state == ERROR_STATE;
        let mut ext = lang.ext_state(parse_state);
        let last_ext = self.st.heads[version].ext;
        let (mut found_external, mut ext_idx, mut ext_changed, mut ext_lossy) =
            (false, 0usize, false, false);
        let mut skipped_error = false;
        let (mut first_char, mut err_start, mut err_end) = (0u32, Len::default(), Len::default());
        self.lexer.reset(start);
        loop {
            let cur = self.lexer.pos;
            if ext != 0
                && let Some(sc) = self.scanner.as_mut()
            {
                let stateless = sc.is_stateless();
                self.lexer.start();
                if !stateless
                    && (self.scanner_synced_ext != last_ext || {
                        #[cfg(test)]
                        {
                            self.force_deser
                        }
                        #[cfg(not(test))]
                        {
                            false
                        }
                    })
                {
                    sc.deserialize(self.a.ext_bytes(last_ext));
                    self.scanner_synced_ext = last_ext;
                }
                let mut sl = ScanLexer::new(&mut self.lexer);
                let mut found = sc.scan(&mut sl, lang.ext_valid_row(ext));
                let res = sl.result as usize;
                self.lexer.finish();
                if self.lexer.timed_out {
                    self.aborted = true;
                    return NONE;
                }
                if found {
                    if res < lang.ext_symbol_map.len() {
                        let (changed, lossy) = if stateless {
                            (false, false)
                        } else {
                            self.ext_buf.clear();
                            sc.serialize(&mut self.ext_buf);
                            // 状态型扫描器序列化为空（如 Bash 超限清空）或达到 256B 以上时可能发生有损截断，
                            // 禁止跳过下一次 deserialize 以保持与每次反序列化严格一致。
                            let lossy = self.ext_buf.is_empty() || self.ext_buf.len() >= 256;
                            (self.ext_buf.as_slice() != self.a.ext_bytes(last_ext), lossy)
                        };
                        let end = self.lexer.token_end.unwrap_or(self.lexer.pos);
                        if end.bytes <= cur.bytes && !changed {
                            // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                            let next = unsafe {
                                lang_next_state::<USE_AVX2>(
                                    lang,
                                    parse_state,
                                    lang.ext_symbol_map[res],
                                )
                            };
                            if error_mode
                                || !self.st.has_advanced_since_error(&self.a, version)
                                || next == parse_state
                            {
                                found = false;
                            }
                        }
                        if found {
                            ext_changed = changed;
                            ext_lossy = lossy;
                            if !stateless && (changed || lossy) {
                                // 状态已变或有损截断，待下方的 intern_ext 决定是否可继续复用同步缓存
                                self.scanner_synced_ext = NONE;
                            }
                        } else if !stateless && (changed || lossy) {
                            self.scanner_synced_ext = NONE;
                        }
                    } else {
                        found = false;
                        if !stateless {
                            self.scanner_synced_ext = NONE;
                        }
                    }
                } else if !stateless && !sc.clean_on_false() {
                    self.scanner_synced_ext = NONE;
                }
                if found {
                    found_external = true;
                    ext_idx = res;
                    break;
                }
                self.lexer.reset(cur);
            }
            self.lexer.start();
            // SAFETY: 透传本函数的 `USE_AVX2` 契约。
            let found = unsafe { lex_run::<USE_AVX2>(&mut self.lexer, &lang.lex, mode) };
            self.lexer.finish();
            if self.lexer.timed_out {
                self.aborted = true;
                return NONE;
            }
            if found {
                break;
            }
            if !error_mode {
                error_mode = true;
                mode = lang.lex_modes[ERROR_STATE as usize];
                ext = lang.ext_state(ERROR_STATE);
                self.lexer.reset(start);
                continue;
            }
            if !skipped_error {
                skipped_error = true;
                err_start = self.lexer.token_start;
                err_end = self.lexer.token_start;
                first_char = self.lexer.look();
            }
            if self.lexer.pos.bytes == err_end.bytes {
                if self.lexer.eof() {
                    self.lexer.result = SYM_ERROR;
                    break;
                }
                self.lexer.advance(false);
            }
            err_end = self.lexer.pos;
        }
        if skipped_error {
            let leaf = self.a.new_leaf(
                lang,
                SYM_ERROR,
                err_start.sub(start),
                err_end.sub(err_start),
            );
            self.a.n_mut(leaf).set_lchar(first_char);
            return leaf;
        }
        let mut symbol = self.lexer.result;
        let te = self.lexer.token_end.unwrap_or(self.lexer.pos);
        let ts = if te.bytes < self.lexer.token_start.bytes {
            te
        } else {
            self.lexer.token_start
        };
        let mut is_keyword = false;
        if found_external {
            symbol = lang.ext_symbol_map[ext_idx];
        } else if symbol == lang.keyword_capture_token && symbol != 0 {
            let s_byte = ts.bytes as usize;
            let e_byte = te.bytes as usize;
            let word = &self.lexer.input[s_byte..e_byte];
            let next_b = self.lexer.input.get(e_byte).copied();
            match lang.kw_table.lookup(word, next_b) {
                KwLookup::None => {}
                KwLookup::Match(kw_sym) => {
                    is_keyword = true;
                    // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                    let has_act =
                        unsafe { lang_has_actions::<USE_AVX2>(lang, parse_state, kw_sym) };
                    if has_act || lang.is_reserved(parse_state, kw_sym) {
                        symbol = kw_sym;
                    }
                }
                KwLookup::Fallback => {
                    let end_byte = te.bytes;
                    self.lexer.reset(ts);
                    self.lexer.start();
                    // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                    is_keyword =
                        unsafe { lex_run::<USE_AVX2>(&mut self.lexer, &lang.keyword_lex, 0) };
                    self.lexer.finish();
                    if self.lexer.timed_out {
                        self.aborted = true;
                        return NONE;
                    }
                    let kend = self.lexer.token_end.unwrap_or(self.lexer.pos);
                    if is_keyword && kend.bytes == end_byte {
                        let ksym = self.lexer.result;
                        // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                        let has_act =
                            unsafe { lang_has_actions::<USE_AVX2>(lang, parse_state, ksym) };
                        if has_act || lang.is_reserved(parse_state, ksym) {
                            symbol = ksym;
                        }
                    }
                }
            }
        }
        let leaf = self.a.new_leaf(lang, symbol, ts.sub(start), te.sub(ts));
        if is_keyword {
            self.a.n_mut(leaf).set_flag(F_KEYWORD);
        }
        if found_external {
            let idx = if !ext_changed {
                last_ext
            } else {
                let id = self.a.intern_ext(&self.ext_buf);
                if !ext_lossy {
                    self.scanner_synced_ext = id;
                }
                id
            };
            self.a.set_ext(leaf, idx);
        }
        leaf
    }

    #[inline(always)]
    pub fn shift(&mut self, version: usize, state: u16, lookahead: u32, extra: bool) {
        let mut t = lookahead;
        let ln = *self.a.n(t);
        if extra != ln.extra() && ln.child_count() == 0 {
            let mut c = ln;
            if extra {
                c.set_flag(F_EXTRA);
            } else {
                c.clear_flag(F_EXTRA);
            }
            self.a.nodes.push(c);
            t = (self.a.nodes.len() - 1) as u32;
        }
        self.st.push(&self.a, version, t, false, state);
    }

    /// 受信任热路径内部版本。
    ///
    /// # Safety
    /// 调用方必须保证 `self.a` 与 `self.st` 满足由 `Parser::run` 建立的结构归纳不变量，且 `lookahead` 有效。
    #[inline(always)]
    unsafe fn shift_unchecked(&mut self, version: usize, state: u16, lookahead: u32, extra: bool) {
        let mut t = lookahead;
        // SAFETY: 由调用方保证 `lookahead` 为 `self.a` 内有效节点下标。
        let ln = *unsafe { self.a.n_unchecked(t) };
        if extra != ln.extra() && ln.child_count() == 0 {
            let mut c = ln;
            if extra {
                c.set_flag(F_EXTRA);
            } else {
                c.clear_flag(F_EXTRA);
            }
            self.a.nodes.push(c);
            t = (self.a.nodes.len() - 1) as u32;
        }
        // SAFETY: 由调用方保证栈与竞技场不变量成立。
        unsafe { self.st.push_unchecked(&self.a, version, t, false, state) };
    }

    fn remove_trailing_extras(&self, v: &mut Vec<u32>) -> Vec<u32> {
        let mut out = Vec::new();
        while let Some(&l) = v.last() {
            if self.a.n(l).extra() {
                out.push(l);
                v.pop();
            } else {
                break;
            }
        }
        out.reverse();
        out
    }

    /// 官方 `ts_parser__select_tree`：true 表示选右边。
    pub fn select_tree(&mut self, left: u32, right: u32) -> bool {
        if left == NONE {
            return true;
        }
        if right == NONE {
            return false;
        }
        let (lc, rc) = (self.a.cost(left), self.a.cost(right));
        if rc < lc {
            return true;
        }
        if lc < rc {
            return false;
        }
        let (ld, rd) = (self.a.dprec(left), self.a.dprec(right));
        if rd > ld {
            return true;
        }
        if ld > rd {
            return false;
        }
        if lc > 0 {
            return true;
        }
        self.a.compare(left, right) > 0
    }

    /// Elkhound 单版本线性原地归约：不新建/移除 `Head`、不逆序子树、原地回收 `SNode`。
    ///
    /// # Safety
    /// - 当 `USE_AVX2 == true` 时，调用方必须已确认当前 CPU 支持 AVX2；
    /// - 调用方必须保证 `self.a` 与 `self.st` 满足由 `Parser::run` 建立的结构归纳不变量。
    #[inline(always)]
    unsafe fn reduce_linear_impl<const USE_AVX2: bool>(
        &mut self,
        symbol: u16,
        count: u16,
        dprec: i16,
        prod: u16,
        end_of_extra: bool,
    ) -> bool {
        // SAFETY: 由调用方保证 `self.a` 与 `self.st` 结构不变量成立。
        if !unsafe {
            self.st
                .reduce_linear_pop_unchecked(&self.a, count as u32, &mut self.scratch_trees)
        } {
            return false;
        }
        let lang = self.lang;
        let total = self.scratch_trees.len();
        let mut split = total;
        // SAFETY: `scratch_trees` 中全部元素均来自受信任栈边，为 `self.a` 内有效节点下标。
        while split > 0
            && unsafe {
                self.a
                    .n_unchecked(*self.scratch_trees.get_unchecked(split - 1))
            }
            .extra()
        {
            split -= 1;
        }
        // SAFETY: `scratch_trees[..split]` 均为受信任节点下标。
        let parent = unsafe {
            self.a
                .new_node_unchecked(lang, symbol, &self.scratch_trees[..split], prod)
        };
        // SAFETY: `heads.len() == 1` 且栈不变量成立。
        let state = unsafe { self.st.state_unchecked(0) };
        // SAFETY: 透传本函数的 `USE_AVX2` 契约。
        let next_state = unsafe { lang_next_state::<USE_AVX2>(lang, state, symbol) };
        if end_of_extra && next_state == state {
            // SAFETY: `parent` 刚由 `new_node_unchecked` 分配。
            unsafe { self.a.n_mut_unchecked(parent) }.set_flag(F_EXTRA);
        }
        if dprec != 0 {
            self.a.add_dprec(parent, dprec as i32);
        }
        // SAFETY: 栈与竞技场不变量成立。
        unsafe {
            self.st
                .push_unchecked(&self.a, 0, parent, false, next_state)
        };
        for i in split..total {
            // SAFETY: `i < total == self.scratch_trees.len()`。
            let t = unsafe { *self.scratch_trees.get_unchecked(i) };
            // SAFETY: 栈与竞技场不变量成立。
            unsafe { self.st.push_unchecked(&self.a, 0, t, false, next_state) };
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reduce(
        &mut self,
        version: usize,
        symbol: u16,
        count: u16,
        dprec: i16,
        prod: u16,
        is_fragile: bool,
        end_of_extra: bool,
    ) -> Option<usize> {
        let lang = self.lang;
        let initial = self.st.version_count();
        let halted = self.st.halted_count();
        let max_v = self.limits.max_versions;
        let _ = is_fragile;
        if let Some(sv) =
            self.st
                .pop_count_fast(&self.a, version, count as u32, &mut self.scratch_trees)
        {
            if sv > max_v + MAX_VERSION_COUNT_OVERFLOW + halted {
                self.st.remove_version(sv);
                return if self.st.version_count() > initial {
                    Some(initial)
                } else {
                    None
                };
            }
            let total = self.scratch_trees.len();
            let mut split = total;
            while split > 0 && self.a.n(self.scratch_trees[split - 1]).extra() {
                split -= 1;
            }
            let parent = self
                .a
                .new_node(lang, symbol, &self.scratch_trees[..split], prod);
            let state = self.st.state(sv);
            let next_state = lang.next_state(state, symbol);
            if end_of_extra && next_state == state {
                self.a.n_mut(parent).set_flag(F_EXTRA);
            }
            if dprec != 0 {
                self.a.add_dprec(parent, dprec as i32);
            }
            self.st.push(&self.a, sv, parent, false, next_state);
            for i in split..total {
                let t = self.scratch_trees[i];
                self.st.push(&self.a, sv, t, false, next_state);
            }
            for j in 0..sv {
                if j == version {
                    continue;
                }
                if self.st.merge(&self.a, j, sv) {
                    break;
                }
            }
            return if self.st.version_count() > initial {
                Some(initial)
            } else {
                None
            };
        }
        let pop = self.st.pop_count(&self.a, version, count as u32);
        let mut removed = 0usize;
        let mut i = 0;
        let mut pop: Vec<Option<crate::stack::Slice>> = pop.into_iter().map(Some).collect();
        let n = pop.len();
        while i < n {
            let slice = pop[i].take().unwrap();
            let sv = slice.version - removed;
            if sv > max_v + MAX_VERSION_COUNT_OVERFLOW + halted {
                self.st.remove_version(sv);
                removed += 1;
                while i + 1 < n && pop[i + 1].as_ref().unwrap().version == slice.version {
                    i += 1;
                }
                i += 1;
                continue;
            }
            let mut children = slice.trees;
            let mut trailing = self.remove_trailing_extras(&mut children);
            let mut parent = self.a.new_node(lang, symbol, &children, prod);
            while i + 1 < n && pop[i + 1].as_ref().unwrap().version == slice.version {
                i += 1;
                let mut next = pop[i].take().unwrap().trees;
                let trailing2 = self.remove_trailing_extras(&mut next);
                // 官方 select_children：用临时节点比较，再丢掉
                let (nl, kl, cl) = (self.a.nodes.len(), self.a.kids.len(), self.a.cold.len());
                let scratch = self.a.new_node(lang, self.a.n(parent).sym, &next, 0);
                let take_new = self.select_tree(parent, scratch);
                self.a.nodes.truncate(nl);
                self.a.kids.truncate(kl);
                self.a.cold.truncate(cl);
                self.a.vc_cache.truncate(nl);
                if take_new {
                    trailing = trailing2;
                    parent = self.a.new_node(lang, symbol, &next, prod);
                }
            }
            let state = self.st.state(sv);
            let next_state = lang.next_state(state, symbol);
            if end_of_extra && next_state == state {
                self.a.n_mut(parent).set_flag(F_EXTRA);
            }
            if dprec != 0 {
                self.a.add_dprec(parent, dprec as i32);
            }
            self.st.push(&self.a, sv, parent, false, next_state);
            for &t in &trailing {
                self.st.push(&self.a, sv, t, false, next_state);
            }
            for j in 0..sv {
                if j == version {
                    continue;
                }
                if self.st.merge(&self.a, j, sv) {
                    removed += 1;
                    break;
                }
            }
            i += 1;
        }
        if self.st.version_count() > initial {
            Some(initial)
        } else {
            None
        }
    }

    pub fn accept(&mut self, version: usize, lookahead: u32) {
        let lang = self.lang;
        self.st.push(&self.a, version, lookahead, false, 1);
        let pop = self.st.pop_all(&self.a, version);
        let first_version = pop.first().map(|s| s.version);
        for slice in pop {
            let mut trees = slice.trees;
            let mut root = NONE;
            for j in (0..trees.len()).rev() {
                let t = trees[j];
                if !self.a.n(t).extra() {
                    let ch: Vec<u32> = self.a.children(t).to_vec();
                    trees.splice(j..j + 1, ch);
                    let (sym, prod) = (self.a.n(t).sym, self.a.n(t).prod);
                    root = self.a.new_node(lang, sym, &trees, prod);
                    break;
                }
            }
            if root == NONE {
                continue;
            }
            self.accept_count += 1;
            if self.finished != NONE {
                if self.select_tree(self.finished, root) {
                    self.finished = root;
                }
            } else {
                self.finished = root;
            }
        }
        if let Some(v) = first_version {
            self.st.remove_version(v);
        }
        self.st.halt(version);
    }

    #[inline]
    fn try_keyword_fallback(&mut self, state: u16, lookahead: &mut u32) -> Option<u64> {
        // SAFETY: `USE_AVX2 == false` 无硬件前置要求。
        unsafe { self.try_keyword_fallback_impl::<false>(state, lookahead) }
    }

    /// # Safety
    /// 当 `USE_AVX2 == true` 时，调用方必须已确认当前 CPU 支持 AVX2。
    #[inline(always)]
    unsafe fn try_keyword_fallback_impl<const USE_AVX2: bool>(
        &mut self,
        state: u16,
        lookahead: &mut u32,
    ) -> Option<u64> {
        let lang = self.lang;
        if *lookahead == NONE {
            return None;
        }
        let n = *self.a.n(*lookahead);
        if n.is_keyword() && n.sym != lang.keyword_capture_token && !lang.is_reserved(state, n.sym)
        {
            // SAFETY: 透传本函数的 `USE_AVX2` 契约。
            let alt =
                unsafe { lang_fast_action::<USE_AVX2>(lang, state, lang.keyword_capture_token) };
            if alt != FA_EMPTY {
                let mut c = n;
                c.sym = lang.keyword_capture_token;
                let nf = lang.node_flags_fast(c.sym) as u32;
                c.packed = (c.packed & !((F_VISIBLE | F_NAMED) as u32)) | nf;
                self.a.nodes.push(c);
                *lookahead = (self.a.nodes.len() - 1) as u32;
                return Some(alt);
            }
        }
        None
    }

    /// 官方 `ts_parser__advance`：返回 false 表示超出资源上限。
    pub fn advance(&mut self, version: usize) -> bool {
        let lang = self.lang;
        let mut state = self.st.state(version);
        let mut lookahead = NONE;
        let mut fa = FA_EMPTY;
        let mut needs_lex = true;
        loop {
            if needs_lex {
                needs_lex = false;
                lookahead = self.lex(version, state);
                if self.aborted {
                    return false;
                }
                let sym = if lookahead != NONE {
                    self.a.n(lookahead).sym
                } else {
                    0
                };
                fa = lang.fast_action(state, sym);
            }
            self.steps += 1;
            if self.over_budget() || self.st.depth(version) as usize > self.limits.max_stack_depth {
                self.aborted = true;
                return false;
            }
            let leaf_sym = if lookahead != NONE {
                self.a.n(lookahead).sym
            } else {
                0
            };
            match fa_tag(fa) {
                FA_SHIFT => {
                    if !fa_shift_rep(fa) {
                        let extra = fa_shift_extra(fa);
                        let next = if extra { state } else { fa_shift_state(fa) };
                        self.shift(version, next, lookahead, extra);
                        return true;
                    }
                    // 仅含 repetition shift 视同无动作，继续走关键字回退/暂停逻辑
                }
                FA_REDUCE => {
                    let eoe = lookahead == NONE;
                    let rv = self.reduce(
                        version,
                        fa_reduce_symbol(fa),
                        fa_reduce_count(fa),
                        fa_reduce_dprec(fa),
                        fa_reduce_prod(fa),
                        false,
                        eoe,
                    );
                    if let Some(rv) = rv {
                        self.st.renumber_version(rv, version);
                        state = self.st.state(version);
                        if lookahead == NONE {
                            needs_lex = true;
                        } else {
                            fa = lang.fast_action(state, leaf_sym);
                        }
                        continue;
                    }
                    self.st.halt(version);
                    return true;
                }
                FA_ACCEPT => {
                    self.accept(version, lookahead);
                    return true;
                }
                FA_RECOVER => {
                    self.recover(version, lookahead);
                    return true;
                }
                FA_MULTI => {
                    let start = fa_multi_start(fa);
                    let len = fa_multi_len(fa);
                    let actions = &lang.actions[start..start + len];
                    let mut did_reduce = false;
                    let mut last_reduction: Option<usize> = None;
                    for act in actions {
                        match *act {
                            Action::Shift {
                                state: s,
                                extra,
                                repetition,
                            } => {
                                if repetition {
                                    continue;
                                }
                                let next = if extra { state } else { s };
                                self.shift(version, next, lookahead, extra);
                                return true;
                            }
                            Action::Reduce {
                                symbol,
                                count,
                                dprec,
                                prod,
                            } => {
                                let eoe = lookahead == NONE;
                                if let Some(rv) =
                                    self.reduce(version, symbol, count, dprec, prod, true, eoe)
                                {
                                    last_reduction = Some(rv);
                                }
                                did_reduce = true;
                            }
                            Action::Accept => {
                                self.accept(version, lookahead);
                                return true;
                            }
                            Action::Recover => {
                                self.recover(version, lookahead);
                                return true;
                            }
                            Action::Header(_) => {}
                        }
                    }
                    if let Some(rv) = last_reduction {
                        self.st.renumber_version(rv, version);
                        state = self.st.state(version);
                        if lookahead == NONE {
                            needs_lex = true;
                        } else {
                            fa = lang.fast_action(state, leaf_sym);
                        }
                        continue;
                    }
                    if did_reduce {
                        self.st.halt(version);
                        return true;
                    }
                }
                _ => {}
            }
            if let Some(alt) = self.try_keyword_fallback(state, &mut lookahead) {
                fa = alt;
                continue;
            }
            if state == ERROR_STATE {
                self.recover(version, lookahead);
                return true;
            }
            self.st.pause(version, lookahead);
            return true;
        }
    }

    /// Elkhound 单版本确定性 LR(1) 紧致主循环（基准 SSE2 / NEON / 标量版）。
    ///
    /// # Safety
    /// 调用方必须保证 `self.a` 与 `self.st` 满足由 `Parser::run` 建立的结构归纳不变量。
    unsafe fn run_single_lr1_base(&mut self, last_position: &mut u32) -> usize {
        // SAFETY: 透传受信任结构不变量；`USE_AVX2 == false` 无硬件前置要求。
        unsafe { self.run_single_lr1_impl::<false>(last_position) }
    }

    /// Elkhound 单版本确定性 LR(1) 紧致主循环（全循环 AVX2 内联版，彻底消除每词元 `vzeroupper`）。
    ///
    /// # Safety
    /// - 调用方必须已确认当前 CPU 支持 AVX2；
    /// - 调用方必须保证 `self.a` 与 `self.st` 满足由 `Parser::run` 建立的结构归纳不变量。
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn run_single_lr1_avx2(&mut self, last_position: &mut u32) -> usize {
        // SAFETY: 本函数由 `#[target_feature(enable = "avx2")]` 保护且调用方已检查 CPU 特性与结构不变量。
        unsafe { self.run_single_lr1_impl::<true>(last_position) }
    }

    /// Elkhound 单版本确定性 LR(1) 紧致主循环核心：
    ///
    /// 在 `version_count == 1 && Active && finished == NONE && state != ERROR_STATE`
    /// 期间连续处理移入与原地线性归约，跳过每词元 `condense_stack` / `Instant::now` / `Head` 增删；
    /// 遇 GLR 分叉、错误暂停、接收或超限时无缝交回通用 GLR 调度器，返回下一待推进的版本号。
    ///
    /// # Safety
    /// - 当 `USE_AVX2 == true` 时，调用方必须已确认当前 CPU 支持 AVX2；
    /// - 调用方必须保证 `self.a` 与 `self.st` 满足由 `Parser::run` 建立的结构归纳不变量。
    #[inline(always)]
    unsafe fn run_single_lr1_impl<const USE_AVX2: bool>(
        &mut self,
        last_position: &mut u32,
    ) -> usize {
        let lang = self.lang;
        // SAFETY: 入口已确认 `version_count == 1` 且满足受信任结构不变量。
        let mut state = unsafe { self.st.state_unchecked(0) };
        let mut lookahead = NONE;
        let mut leaf_sym = 0u16;
        let mut fa = FA_EMPTY;
        let mut needs_lex = true;

        loop {
            if needs_lex {
                needs_lex = false;
                // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                lookahead = unsafe { self.lex_impl::<USE_AVX2>(0, state) };
                if self.aborted {
                    return 0;
                }
                leaf_sym = if lookahead != NONE {
                    // SAFETY: `lookahead` 刚由 `lex_impl` 在 `self.a` 中分配。
                    unsafe { self.a.n_unchecked(lookahead) }.sym
                } else {
                    0
                };
                // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                fa = unsafe { lang_fast_action::<USE_AVX2>(lang, state, leaf_sym) };
            }
            self.steps += 1;
            // SAFETY: `heads.len() == 1` 且满足受信任结构不变量。
            if self.over_budget()
                || unsafe { self.st.depth_unchecked(0) } as usize > self.limits.max_stack_depth
            {
                self.aborted = true;
                return 0;
            }

            match fa_tag(fa) {
                FA_SHIFT => {
                    if !fa_shift_rep(fa) {
                        let extra = fa_shift_extra(fa);
                        let next = if extra { state } else { fa_shift_state(fa) };
                        // SAFETY: 受信任结构不变量与有效 `lookahead`。
                        unsafe { self.shift_unchecked(0, next, lookahead, extra) };
                        state = next;
                        // SAFETY: `heads.len() == 1` 且满足受信任结构不变量。
                        let pos = unsafe { self.st.position_unchecked(0) }.bytes;
                        if pos > *last_position {
                            *last_position = pos;
                            // SAFETY: `heads.len() == 1` 且 `h0.node < st.nodes.len()`。
                            unsafe {
                                let h0 = self.st.heads.get_unchecked_mut(0);
                                if h0.node_count_at_last_error != 0 {
                                    let nc =
                                        self.st.nodes.get_unchecked(h0.node as usize).node_count;
                                    if nc < h0.node_count_at_last_error {
                                        h0.node_count_at_last_error = nc;
                                    }
                                }
                            }
                        }
                        if self.a.nodes.len() > MIN_TRIGGER.max(self.live_after.saturating_mul(2))
                            || self.st.nodes.len()
                                > ST_MIN_TRIGGER.max(self.live_st_after.saturating_mul(2))
                        {
                            self.maybe_compact();
                        }
                        if state == ERROR_STATE {
                            return 0;
                        }
                        needs_lex = true;
                        continue;
                    }
                }
                FA_REDUCE => {
                    let eoe = lookahead == NONE;
                    let sym = fa_reduce_symbol(fa);
                    let cnt = fa_reduce_count(fa);
                    let dp = fa_reduce_dprec(fa);
                    let prod = fa_reduce_prod(fa);
                    // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                    if unsafe { self.reduce_linear_impl::<USE_AVX2>(sym, cnt, dp, prod, eoe) } {
                        state = self.st.state(0);
                        if state == ERROR_STATE && lookahead == NONE {
                            return 0;
                        }
                        if lookahead == NONE {
                            needs_lex = true;
                        } else {
                            // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                            fa = unsafe { lang_fast_action::<USE_AVX2>(lang, state, leaf_sym) };
                        }
                        continue;
                    }
                    // 越过 linear_base：退回通用 reduce（底层 GSS 可能分叉出多个版本）
                    if let Some(rv) = self.reduce(0, sym, cnt, dp, prod, false, eoe) {
                        self.st.renumber_version(rv, 0);
                        state = self.st.state(0);
                        if lookahead == NONE {
                            needs_lex = true;
                        } else {
                            // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                            fa = unsafe { lang_fast_action::<USE_AVX2>(lang, state, leaf_sym) };
                        }
                        if self.st.version_count() == 1
                            && self.st.heads[0].status == Status::Active
                            && state != ERROR_STATE
                        {
                            continue;
                        }
                        if !self.advance_rest(0, state, lookahead, leaf_sym, fa, needs_lex) {
                            return 0;
                        }
                        let pos = self.st.position(0).bytes;
                        if !self.st.is_active(0) || pos > *last_position {
                            if pos > *last_position {
                                *last_position = pos;
                            }
                            return 1;
                        }
                        return 0;
                    }
                    self.st.halt(0);
                    return 1;
                }
                FA_ACCEPT => {
                    self.accept(0, lookahead);
                    let pos = self.st.position(0).bytes;
                    if pos > *last_position {
                        *last_position = pos;
                    }
                    return 1;
                }
                FA_RECOVER => {
                    self.recover(0, lookahead);
                    let pos = self.st.position(0).bytes;
                    if !self.st.is_active(0) || pos > *last_position {
                        if pos > *last_position {
                            *last_position = pos;
                        }
                        return 1;
                    }
                    return 0;
                }
                FA_MULTI => {
                    let start = fa_multi_start(fa);
                    let len = fa_multi_len(fa);
                    let actions = &lang.actions[start..start + len];
                    let mut did_reduce = false;
                    let mut last_reduction: Option<usize> = None;
                    for act in actions {
                        match *act {
                            Action::Shift {
                                state: s,
                                extra,
                                repetition,
                            } => {
                                if repetition {
                                    continue;
                                }
                                let next = if extra { state } else { s };
                                self.shift(0, next, lookahead, extra);
                                let pos = self.st.position(0).bytes;
                                if pos > *last_position {
                                    *last_position = pos;
                                    return 1;
                                }
                                return 0;
                            }
                            Action::Reduce {
                                symbol,
                                count,
                                dprec,
                                prod,
                            } => {
                                let eoe = lookahead == NONE;
                                if let Some(rv) =
                                    self.reduce(0, symbol, count, dprec, prod, true, eoe)
                                {
                                    last_reduction = Some(rv);
                                }
                                did_reduce = true;
                            }
                            Action::Accept => {
                                self.accept(0, lookahead);
                                let pos = self.st.position(0).bytes;
                                if pos > *last_position {
                                    *last_position = pos;
                                }
                                return 1;
                            }
                            Action::Recover => {
                                self.recover(0, lookahead);
                                let pos = self.st.position(0).bytes;
                                if !self.st.is_active(0) || pos > *last_position {
                                    if pos > *last_position {
                                        *last_position = pos;
                                    }
                                    return 1;
                                }
                                return 0;
                            }
                            Action::Header(_) => {}
                        }
                    }
                    if let Some(rv) = last_reduction {
                        self.st.renumber_version(rv, 0);
                        state = self.st.state(0);
                        if lookahead == NONE {
                            needs_lex = true;
                        } else {
                            // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                            fa = unsafe { lang_fast_action::<USE_AVX2>(lang, state, leaf_sym) };
                        }
                        if self.st.version_count() == 1
                            && self.st.heads[0].status == Status::Active
                            && state != ERROR_STATE
                        {
                            continue;
                        }
                        // 已分叉出多版本：继续完成 version 0 本次 advance
                        if !self.advance_rest(0, state, lookahead, leaf_sym, fa, needs_lex) {
                            return 0;
                        }
                        let pos = self.st.position(0).bytes;
                        if !self.st.is_active(0) || pos > *last_position {
                            if pos > *last_position {
                                *last_position = pos;
                            }
                            return 1;
                        }
                        return 0;
                    }
                    if did_reduce {
                        self.st.halt(0);
                        return 1;
                    }
                }
                _ => {}
            }

            // SAFETY: 透传本函数的 `USE_AVX2` 契约。
            if let Some(alt) =
                unsafe { self.try_keyword_fallback_impl::<USE_AVX2>(state, &mut lookahead) }
            {
                leaf_sym = self.a.n(lookahead).sym;
                fa = alt;
                continue;
            }
            if state == ERROR_STATE {
                self.recover(0, lookahead);
                let pos = self.st.position(0).bytes;
                if !self.st.is_active(0) || pos > *last_position {
                    if pos > *last_position {
                        *last_position = pos;
                    }
                    return 1;
                }
                return 0;
            }
            self.st.pause(0, lookahead);
            return 1;
        }
    }

    /// 接续完成已持有前瞻记号的 `advance`（仅在单版本快路径内刚发生 GLR 分叉时调用）。
    fn advance_rest(
        &mut self,
        version: usize,
        mut state: u16,
        mut lookahead: u32,
        mut leaf_sym: u16,
        mut fa: u64,
        mut needs_lex: bool,
    ) -> bool {
        let lang = self.lang;
        loop {
            if needs_lex {
                needs_lex = false;
                lookahead = self.lex(version, state);
                if self.aborted {
                    return false;
                }
                leaf_sym = if lookahead != NONE {
                    self.a.n(lookahead).sym
                } else {
                    0
                };
                fa = lang.fast_action(state, leaf_sym);
            }
            self.steps += 1;
            if self.over_budget() || self.st.depth(version) as usize > self.limits.max_stack_depth {
                self.aborted = true;
                return false;
            }
            match fa_tag(fa) {
                FA_SHIFT => {
                    if !fa_shift_rep(fa) {
                        let extra = fa_shift_extra(fa);
                        let next = if extra { state } else { fa_shift_state(fa) };
                        self.shift(version, next, lookahead, extra);
                        return true;
                    }
                }
                FA_REDUCE => {
                    let eoe = lookahead == NONE;
                    if let Some(rv) = self.reduce(
                        version,
                        fa_reduce_symbol(fa),
                        fa_reduce_count(fa),
                        fa_reduce_dprec(fa),
                        fa_reduce_prod(fa),
                        false,
                        eoe,
                    ) {
                        self.st.renumber_version(rv, version);
                        state = self.st.state(version);
                        if lookahead == NONE {
                            needs_lex = true;
                        } else {
                            fa = lang.fast_action(state, leaf_sym);
                        }
                        continue;
                    }
                    self.st.halt(version);
                    return true;
                }
                FA_ACCEPT => {
                    self.accept(version, lookahead);
                    return true;
                }
                FA_RECOVER => {
                    self.recover(version, lookahead);
                    return true;
                }
                FA_MULTI => {
                    let start = fa_multi_start(fa);
                    let len = fa_multi_len(fa);
                    let actions = &lang.actions[start..start + len];
                    let mut did_reduce = false;
                    let mut last_reduction: Option<usize> = None;
                    for act in actions {
                        match *act {
                            Action::Shift {
                                state: s,
                                extra,
                                repetition,
                            } => {
                                if repetition {
                                    continue;
                                }
                                let next = if extra { state } else { s };
                                self.shift(version, next, lookahead, extra);
                                return true;
                            }
                            Action::Reduce {
                                symbol,
                                count,
                                dprec,
                                prod,
                            } => {
                                let eoe = lookahead == NONE;
                                if let Some(rv) =
                                    self.reduce(version, symbol, count, dprec, prod, true, eoe)
                                {
                                    last_reduction = Some(rv);
                                }
                                did_reduce = true;
                            }
                            Action::Accept => {
                                self.accept(version, lookahead);
                                return true;
                            }
                            Action::Recover => {
                                self.recover(version, lookahead);
                                return true;
                            }
                            Action::Header(_) => {}
                        }
                    }
                    if let Some(rv) = last_reduction {
                        self.st.renumber_version(rv, version);
                        state = self.st.state(version);
                        if lookahead == NONE {
                            needs_lex = true;
                        } else {
                            fa = lang.fast_action(state, leaf_sym);
                        }
                        continue;
                    }
                    if did_reduce {
                        self.st.halt(version);
                        return true;
                    }
                }
                _ => {}
            }
            if let Some(alt) = self.try_keyword_fallback(state, &mut lookahead) {
                leaf_sym = self.a.n(lookahead).sym;
                fa = alt;
                continue;
            }
            if state == ERROR_STATE {
                self.recover(version, lookahead);
                return true;
            }
            self.st.pause(version, lookahead);
            return true;
        }
    }

    /// 主循环。成功后根节点在 `self.finished`（可能是 NONE）。
    pub fn run(&mut self) {
        // O(1) 结构归纳前置校验：仅当 `Arena` 与 `Stack` 处于全新未篡改初始态时启用受信任无检查热路径；
        // 若外部调用方手动改写过公开字段，则退回全边界检查 GLR 路径，确保任何安全调用均绝对无 UB。
        let trusted = self.a.nodes.is_empty()
            && self.a.kids.is_empty()
            && self.a.cold.is_empty()
            && self.st.nodes.len() == 1
            && self.st.heads.len() == 1
            && self.st.heads[0].node == 0
            && self.st.nodes[0].link_len == 0
            && self.st.linear_base == 0
            && self.finished == NONE;
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = crate::hw::has_avx2();
        let mut last_position = 0u32;
        loop {
            let mut version = 0usize;
            if trusted
                && self.st.version_count() == 1
                && self.st.heads[0].status == Status::Active
                && self.finished == NONE
                && self.st.state(0) != ERROR_STATE
            {
                version = {
                    #[cfg(target_arch = "x86_64")]
                    if use_avx2 {
                        // SAFETY: 已通过 `crate::hw::has_avx2()` 验证 CPU 支持 AVX2，且 `trusted` 保证结构不变量成立。
                        unsafe { self.run_single_lr1_avx2(&mut last_position) }
                    } else {
                        // SAFETY: `trusted` 保证结构不变量成立。
                        unsafe { self.run_single_lr1_base(&mut last_position) }
                    }
                    #[cfg(not(target_arch = "x86_64"))]
                    {
                        // SAFETY: `trusted` 保证结构不变量成立。
                        unsafe { self.run_single_lr1_base(&mut last_position) }
                    }
                };
                if self.aborted {
                    return;
                }
            }
            let version_count;
            loop {
                let vc = self.st.version_count();
                if version >= vc {
                    version_count = vc;
                    break;
                }
                while self.st.is_active(version) {
                    if !self.advance(version) {
                        return;
                    }
                    let position = self.st.position(version).bytes;
                    if position > last_position || (version > 0 && position == last_position) {
                        last_position = position;
                        break;
                    }
                }
                version += 1;
            }
            let min_cost = self.condense_stack();
            if self.aborted || (self.deadline.is_some() && self.check_timeout_now()) {
                return;
            }
            self.maybe_compact();
            if self.finished != NONE && self.a.cost(self.finished) < min_cost {
                self.st.clear();
                break;
            }
            if version_count == 0 {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ParseTree;
    use crate::langs::Lang;

    impl Parser<'_> {
        fn run_base_only(&mut self) {
            let mut last_position = 0u32;
            let trusted = self.a.nodes.is_empty()
                && self.a.kids.is_empty()
                && self.a.cold.is_empty()
                && self.st.nodes.len() == 1
                && self.st.heads.len() == 1
                && self.st.heads[0].node == 0
                && self.st.nodes[0].link_len == 0
                && self.st.linear_base == 0
                && self.finished == NONE;
            loop {
                let mut version = 0usize;
                if trusted
                    && self.st.version_count() == 1
                    && self.st.heads[0].status == Status::Active
                    && self.finished == NONE
                    && self.st.state(0) != ERROR_STATE
                {
                    // SAFETY: `trusted` 已验证初始不变量。
                    version = unsafe { self.run_single_lr1_base(&mut last_position) };
                    if self.aborted {
                        return;
                    }
                }
                let version_count;
                loop {
                    let vc = self.st.version_count();
                    if version >= vc {
                        version_count = vc;
                        break;
                    }
                    while self.st.is_active(version) {
                        if !self.advance(version) {
                            return;
                        }
                        let position = self.st.position(version).bytes;
                        if position > last_position || (version > 0 && position == last_position) {
                            last_position = position;
                            break;
                        }
                    }
                    version += 1;
                }
                let min_cost = self.condense_stack();
                if self.aborted || (self.deadline.is_some() && self.check_timeout_now()) {
                    return;
                }
                self.maybe_compact();
                if self.finished != NONE && self.a.cost(self.finished) < min_cost {
                    self.st.clear();
                    break;
                }
                if version_count == 0 {
                    break;
                }
            }
        }

        fn run_glr_only(&mut self) {
            let mut last_position = 0u32;
            loop {
                let mut version = 0usize;
                let version_count;
                loop {
                    let vc = self.st.version_count();
                    if version >= vc {
                        version_count = vc;
                        break;
                    }
                    while self.st.is_active(version) {
                        if !self.advance(version) {
                            return;
                        }
                        let position = self.st.position(version).bytes;
                        if position > last_position || (version > 0 && position == last_position) {
                            last_position = position;
                            break;
                        }
                    }
                    version += 1;
                }
                let min_cost = self.condense_stack();
                if self.aborted || (self.deadline.is_some() && self.check_timeout_now()) {
                    return;
                }
                self.maybe_compact();
                if self.finished != NONE && self.a.cost(self.finished) < min_cost {
                    self.st.clear();
                    break;
                }
                if version_count == 0 {
                    break;
                }
            }
        }
    }

    fn sexp_with(lang: &Language, input: &[u8], mode: u8, force_deser: bool) -> String {
        let mut p = Parser::try_new(lang, input, Limits::default()).unwrap();
        p.force_deser = force_deser;
        match mode {
            0 => p.run(),
            1 => p.run_base_only(),
            _ => p.run_glr_only(),
        }
        assert!(!p.aborted && p.finished != NONE);
        ParseTree {
            arena: p.a,
            root: p.finished,
            truncated: false,
            input_len: input.len(),
        }
        .to_sexp(lang)
    }

    #[test]
    fn r_scanner_and_bash_overflow_sync_matches_always_deserialize() {
        let r = Lang::R.table().unwrap();
        let r_cases: [&[u8]; 4] = [
            b"{\n  f((1, 2)\n  }\n  }\n",
            b"{\n  f((1, 2)\n  }\n  x <- 1\n  }\n",
            b"{\n  f((1, 2)\n  }\n  x\n  y\n  }\n",
            b"f({\n  f((1, 2)\n  }\n  }\n)\n",
        ];
        for inp in r_cases {
            let cached = sexp_with(r, inp, 0, false);
            let always = sexp_with(r, inp, 0, true);
            assert_eq!(cached, always, "R scanner sync mismatch on {:?}", inp);
        }

        // Bash 序列化溢出（> 1024 B heredoc 分隔符）不应缓存有损空状态而跳过反序列化
        let bash = Lang::Bash.table().unwrap();
        let long_delim = "A".repeat(1020);
        let overflow = format!("cat <<{long_delim}\nhello\n{long_delim}\n");
        let cached = sexp_with(bash, overflow.as_bytes(), 0, false);
        let always = sexp_with(bash, overflow.as_bytes(), 0, true);
        assert_eq!(cached, always, "Bash overflow scanner sync mismatch");
        assert!(
            cached.contains("MISSING heredoc_end"),
            "expected MISSING heredoc_end on overflow, got: {cached}"
        );
    }

    #[test]
    fn elkhound_avx2_vs_base_vs_glr_parity() {
        let cases: [(&str, &[u8]); 12] = [
            (
                "c",
                b"int f(int a) { if (a) return a + 1; else return 0; }\nint bad( { ;; }\n",
            ),
            (
                "go",
                b"package p\nfunc f(x int) int { return x + 1 }\nfunc broken( {\n",
            ),
            (
                "java",
                b"class A { int f(int x) { return x * 2; } }\nclass B { int ; }\n",
            ),
            (
                "python",
                b"def f(x):\n    if x:\n        return x\n    return 0\ndef bad(:\n",
            ),
            (
                "javascript",
                b"export function f(x) { return x?.a ?? 1; }\nfunction bad( { }\n",
            ),
            (
                "typescript",
                b"interface I<T> { v: T }\nconst a: I<number> = { v: 1 };\nconst b: = ;\n",
            ),
            (
                "rust",
                b"pub fn f(x: i32) -> i32 { let s = r#\"hi\"#; x + s.len() as i32 }\nfn bad( {\n",
            ),
            (
                "bash",
                b"foo() { cat <<'EOF'\nhi\nEOF\n}\nfor i in 1 2; do echo $i; done\n",
            ),
            ("r", b"{\n  f((1, 2)\n  }\n  x <- 1\n  }\n"),
            (
                "html",
                b"<!doctype html><div class=\"a\"><p>hi</div><span>unclosed",
            ),
            (
                "svelte",
                b"<script>let n = 1;</script>{#if n > 0}<p>{n}</p>{/if}",
            ),
            (
                "vue",
                b"<template><div>{{ msg }}</div></template><script>export default {}</script>",
            ),
        ];
        for (tag, src) in cases {
            let lang = Lang::from_tag(tag).unwrap().table().unwrap();
            let avx = sexp_with(lang, src, 0, false);
            let base = sexp_with(lang, src, 1, false);
            let glr = sexp_with(lang, src, 2, false);
            assert_eq!(avx, base, "{tag} AVX2 vs base mismatch");
            assert_eq!(avx, glr, "{tag} Elkhound LR(1) vs pure GLR mismatch");
        }
    }
}
