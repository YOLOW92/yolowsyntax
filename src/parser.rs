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
            || self.a.kids.len() > self.limits.max_nodes.saturating_mul(8)
            || self.st.nodes.len() > self.limits.max_nodes.saturating_mul(2)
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
        let (mut found_external, mut ext_idx, mut ext_changed) = (false, 0usize, false);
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
                if !stateless && self.scanner_synced_ext != last_ext {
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
                if found && res < lang.ext_symbol_map.len() {
                    let changed = if stateless {
                        false
                    } else {
                        self.ext_buf.clear();
                        sc.serialize(&mut self.ext_buf);
                        self.ext_buf.as_slice() != self.a.ext_bytes(last_ext)
                    };
                    let end = self.lexer.token_end.unwrap_or(self.lexer.pos);
                    if end.bytes <= cur.bytes && !changed {
                        // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                        let next = unsafe {
                            lang_next_state::<USE_AVX2>(lang, parse_state, lang.ext_symbol_map[res])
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
                        if !stateless && changed {
                            // 状态已变，待下方的 intern_ext 登记后更新 `scanner_synced_ext`
                            self.scanner_synced_ext = NONE;
                        }
                    } else if !stateless && changed {
                        self.scanner_synced_ext = NONE;
                    }
                } else {
                    found = false;
                    if !stateless && !sc.clean_on_false() {
                        self.scanner_synced_ext = NONE;
                    }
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
                self.scanner_synced_ext = id;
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
    /// 当 `USE_AVX2 == true` 时，调用方必须已确认当前 CPU 支持 AVX2。
    #[inline(always)]
    unsafe fn reduce_linear_impl<const USE_AVX2: bool>(
        &mut self,
        symbol: u16,
        count: u16,
        dprec: i16,
        prod: u16,
        end_of_extra: bool,
    ) -> bool {
        if !self
            .st
            .reduce_linear_pop(&self.a, count as u32, &mut self.scratch_trees)
        {
            return false;
        }
        let lang = self.lang;
        let total = self.scratch_trees.len();
        let mut split = total;
        while split > 0 && self.a.n(self.scratch_trees[split - 1]).extra() {
            split -= 1;
        }
        let parent = self
            .a
            .new_node(lang, symbol, &self.scratch_trees[..split], prod);
        let state = self.st.state(0);
        // SAFETY: 透传本函数的 `USE_AVX2` 契约。
        let next_state = unsafe { lang_next_state::<USE_AVX2>(lang, state, symbol) };
        if end_of_extra && next_state == state {
            self.a.n_mut(parent).set_flag(F_EXTRA);
        }
        if dprec != 0 {
            self.a.add_dprec(parent, dprec as i32);
        }
        self.st.push(&self.a, 0, parent, false, next_state);
        for i in split..total {
            let t = self.scratch_trees[i];
            self.st.push(&self.a, 0, t, false, next_state);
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
    fn run_single_lr1_base(&mut self, last_position: &mut u32) -> usize {
        // SAFETY: `USE_AVX2 == false` 无硬件前置要求。
        unsafe { self.run_single_lr1_impl::<false>(last_position) }
    }

    /// Elkhound 单版本确定性 LR(1) 紧致主循环（全循环 AVX2 内联版，彻底消除每词元 `vzeroupper`）。
    ///
    /// # Safety
    /// 调用方必须已确认当前 CPU 支持 AVX2。
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn run_single_lr1_avx2(&mut self, last_position: &mut u32) -> usize {
        // SAFETY: 本函数由 `#[target_feature(enable = "avx2")]` 保护且调用方已检查 CPU 特性。
        unsafe { self.run_single_lr1_impl::<true>(last_position) }
    }

    /// Elkhound 单版本确定性 LR(1) 紧致主循环核心：
    ///
    /// 在 `version_count == 1 && Active && finished == NONE && state != ERROR_STATE`
    /// 期间连续处理移入与原地线性归约，跳过每词元 `condense_stack` / `Instant::now` / `Head` 增删；
    /// 遇 GLR 分叉、错误暂停、接收或超限时无缝交回通用 GLR 调度器，返回下一待推进的版本号。
    ///
    /// # Safety
    /// 当 `USE_AVX2 == true` 时，调用方必须已确认当前 CPU 支持 AVX2。
    #[inline(always)]
    unsafe fn run_single_lr1_impl<const USE_AVX2: bool>(
        &mut self,
        last_position: &mut u32,
    ) -> usize {
        let lang = self.lang;
        let mut state = self.st.state(0);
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
                    self.a.n(lookahead).sym
                } else {
                    0
                };
                // SAFETY: 透传本函数的 `USE_AVX2` 契约。
                fa = unsafe { lang_fast_action::<USE_AVX2>(lang, state, leaf_sym) };
            }
            self.steps += 1;
            if self.over_budget() || self.st.depth(0) as usize > self.limits.max_stack_depth {
                self.aborted = true;
                return 0;
            }

            match fa_tag(fa) {
                FA_SHIFT => {
                    if !fa_shift_rep(fa) {
                        let extra = fa_shift_extra(fa);
                        let next = if extra { state } else { fa_shift_state(fa) };
                        self.shift(0, next, lookahead, extra);
                        state = next;
                        let h0 = &mut self.st.heads[0];
                        if h0.node_count_at_last_error != 0 {
                            let nc = self.st.nodes[h0.node as usize].node_count;
                            if nc < h0.node_count_at_last_error {
                                h0.node_count_at_last_error = nc;
                            }
                        }
                        let pos = self.st.position(0).bytes;
                        if pos > *last_position {
                            *last_position = pos;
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
                                return 1;
                            }
                            Action::Recover => {
                                self.recover(0, lookahead);
                                return 1;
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
                return 1;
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
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = crate::hw::has_avx2();
        let mut last_position = 0u32;
        loop {
            let mut version = 0usize;
            if self.st.version_count() == 1
                && self.st.heads[0].status == Status::Active
                && self.finished == NONE
                && self.st.state(0) != ERROR_STATE
            {
                version = {
                    #[cfg(target_arch = "x86_64")]
                    if use_avx2 {
                        // SAFETY: 已通过 `crate::hw::has_avx2()` 验证当前 CPU 支持 AVX2。
                        unsafe { self.run_single_lr1_avx2(&mut last_position) }
                    } else {
                        self.run_single_lr1_base(&mut last_position)
                    }
                    #[cfg(not(target_arch = "x86_64"))]
                    {
                        self.run_single_lr1_base(&mut last_position)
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
            if self.aborted || (self.clock_ticks == 0 && self.check_timeout_now()) {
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
