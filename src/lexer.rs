//! 运行时词法器：在 UTF-8 输入上执行 Moore 因子化 + 2-nibble SIMD 自环加速的词法状态机。

use crate::accel::{NO_LOOP, NO_ROW};
use crate::hw;
use crate::table::{EOF_CP, LexTable, NO_SYM};
use crate::tree::Len;
use std::time::Instant;

pub struct Lexer<'a> {
    pub input: &'a [u8],
    pub pos: Len,
    pub token_start: Len,
    pub token_end: Option<Len>,
    pub result: u16,
    pub(crate) deadline: Option<Instant>,
    pub timed_out: bool,
    col_row: u32,
    col_byte: u32,
    col_val: u32,
}

/// 解码一个 UTF-8 码点，非法字节当作 U+FFFD 前进一字节。
#[inline(always)]
pub(crate) fn decode_at(b: &[u8], i: usize) -> (u32, usize) {
    // SAFETY: 调用方保证 `i < b.len()`。
    let c = unsafe { *b.get_unchecked(i) };
    if c < 0x80 {
        return (c as u32, 1);
    }
    decode_utf8_slow(b, i, c)
}

#[cold]
#[inline(never)]
fn decode_utf8_slow(b: &[u8], i: usize, c: u8) -> (u32, usize) {
    let (n, init) = match c {
        0xC2..=0xDF => (2, (c & 0x1F) as u32),
        0xE0..=0xEF => (3, (c & 0x0F) as u32),
        0xF0..=0xF4 => (4, (c & 0x07) as u32),
        _ => return (0xFFFD, 1),
    };
    if i + n > b.len() {
        return (0xFFFD, 1);
    }
    let mut v = init;
    for k in 1..n {
        // SAFETY: `i + k < i + n <= b.len()`。
        let x = unsafe { *b.get_unchecked(i + k) };
        if x & 0xC0 != 0x80 {
            return (0xFFFD, 1);
        }
        v = (v << 6) | (x & 0x3F) as u32;
    }
    let ok = match n {
        2 => v >= 0x80,
        3 => v >= 0x800 && !(0xD800..0xE000).contains(&v),
        _ => (0x10000..=0x10FFFF).contains(&v),
    };
    if ok { (v, n) } else { (0xFFFD, 1) }
}

impl<'a> Lexer<'a> {
    pub fn new(input: &'a [u8]) -> Self {
        Lexer {
            input,
            pos: Len::default(),
            token_start: Len::default(),
            token_end: None,
            result: 0,
            deadline: None,
            timed_out: false,
            col_row: 0,
            col_byte: 0,
            col_val: 0,
        }
    }
    #[inline(always)]
    pub fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
    }
    #[inline]
    pub fn check_deadline(&mut self) -> bool {
        if let Some(dl) = self.deadline
            && Instant::now() >= dl
        {
            self.timed_out = true;
            return true;
        }
        false
    }
    #[inline(always)]
    pub fn reset(&mut self, p: Len) {
        self.pos = p;
    }
    #[inline(always)]
    pub fn start(&mut self) {
        self.token_start = self.pos;
        self.token_end = None;
        self.result = 0;
    }
    #[inline(always)]
    pub fn eof(&self) -> bool {
        self.pos.bytes as usize >= self.input.len()
    }
    /// 当前前瞻码点，输入结束返回 EOF_CP。
    #[inline(always)]
    pub fn look(&self) -> u32 {
        let i = self.pos.bytes as usize;
        if i >= self.input.len() {
            EOF_CP
        } else {
            decode_at(self.input, i).0
        }
    }
    #[inline(always)]
    pub fn advance(&mut self, skip: bool) {
        let i = self.pos.bytes as usize;
        if i < self.input.len() {
            let (c, n) = decode_at(self.input, i);
            self.pos.bytes += n as u32;
            if c == '\n' as u32 {
                self.pos.rows += 1;
            }
        }
        if skip {
            self.token_start = self.pos;
        }
    }
    /// 当前位置在行内的列号（按码点计，对应官方 `get_column`）。
    pub fn column(&mut self) -> u32 {
        let end = (self.pos.bytes as usize).min(self.input.len());
        let (mut i, mut n) = if self.pos.rows == self.col_row && end >= self.col_byte as usize {
            (self.col_byte as usize, self.col_val)
        } else {
            let start = hw::rposition_newline(&self.input[..end]).map_or(0, |k| k + 1);
            (start, 0u32)
        };
        if self.input[i..end].is_ascii() {
            n += (end - i) as u32;
        } else {
            while i < end {
                i += decode_at(self.input, i).1;
                n += 1;
            }
        }
        self.col_row = self.pos.rows;
        self.col_byte = end as u32;
        self.col_val = n;
        n
    }
    #[inline(always)]
    pub fn mark_end(&mut self) {
        self.token_end = Some(self.pos);
    }
    #[inline(always)]
    pub fn finish(&mut self) {
        if self.token_end.is_none() {
            self.mark_end();
        }
    }

    /// 执行一个词法函数，成功返回 true，结果符号在 `self.result`。
    #[inline]
    pub fn run(&mut self, t: &LexTable, state: u16) -> bool {
        self.run_impl::<false>(t, state)
    }

    /// AVX2 热循环专用内联入口（32B `vpshufb` 零 `vzeroupper` 内联执行）。
    ///
    /// # Safety
    /// 调用方必须已确认当前 CPU 支持 AVX2。
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) unsafe fn run_avx2(&mut self, t: &LexTable, state: u16) -> bool {
        self.run_impl::<true>(t, state)
    }

    #[inline(always)]
    fn run_impl<const USE_AVX2: bool>(&mut self, t: &LexTable, mut state: u16) -> bool {
        let sc = t.state_count();
        if t.starts.is_empty() || state as usize >= sc {
            return false;
        }
        let accel = &t.accel;
        if accel.states.len() != sc {
            return self.run_unaccelerated(t, state, sc);
        }

        let input = self.input;
        let len = input.len();
        let input_ptr = input.as_ptr();
        let states_ptr = accel.states.as_ptr();
        let loops_ptr = accel.loops.as_ptr();
        let trans_ptr = accel.trans.as_ptr();
        let cls_ptr = accel.ascii_class.as_ptr();
        let direct = accel.direct;
        let has_deadline = self.deadline.is_some();

        let mut i = self.pos.bytes as usize;
        let mut rows = self.pos.rows;
        let mut found = false;
        let mut stuck = 0u32;
        let mut ticks = 0u32;

        loop {
            if has_deadline {
                ticks = ticks.wrapping_add(1);
                if (ticks & 4095) == 0 {
                    self.pos = Len {
                        bytes: i as u32,
                        rows,
                    };
                    if self.check_deadline() {
                        return false;
                    }
                }
            }

            // SAFETY: 入口及每次转移均保证 `(state as usize) < sc == accel.states.len()`。
            let meta = unsafe { *states_ptr.add(state as usize) };
            if meta.row_off != NO_ROW && i < len {
                // SAFETY: `i < len`。
                let mut b = unsafe { *input_ptr.add(i) };
                if b < 0x80 {
                    let mut fast_ascii = true;
                    if meta.loop_id != NO_LOOP {
                        // SAFETY: 构造 `LexAccel` 时保证 `loop_id < accel.loops.len()`。
                        let sl = unsafe { &*loops_ptr.add(meta.loop_id as usize) };
                        if sl.contains(b) {
                            // 几何游程剥离：AVX2 全内联路径零调用开销，剥离 2 字节（过滤单空格与 2 字符短词），
                            // 非 AVX2 路径剥离 8 字节避开跨特性调用与 `vzeroupper`。
                            let peel_target = if USE_AVX2 { 2usize } else { 8usize };
                            let mut consumed = 1usize;
                            let mut nl = (sl.has_nl && b == b'\n') as u32;
                            let peel_lim = (len - i).min(peel_target);
                            while consumed < peel_lim {
                                // SAFETY: `i + consumed < len`。
                                let nb = unsafe { *input_ptr.add(i + consumed) };
                                if nb >= 0x80 || !sl.contains(nb) {
                                    break;
                                }
                                if sl.has_nl && nb == b'\n' {
                                    nl += 1;
                                }
                                consumed += 1;
                            }
                            if consumed == peel_target && i + peel_target < len {
                                let end_cap = if has_deadline {
                                    len.min(i.saturating_add(4096))
                                } else {
                                    len
                                };
                                // SAFETY: `i + peel_target <= end_cap <= len`。
                                let slice =
                                    unsafe { input.get_unchecked(i + peel_target..end_cap) };
                                let (more, more_nl) = {
                                    #[cfg(target_arch = "x86_64")]
                                    if USE_AVX2 {
                                        // SAFETY: `USE_AVX2 == true` 仅由 `run_avx2`（已确认 AVX2）实例化。
                                        unsafe {
                                            hw::scan_ascii_lut_avx2(
                                                slice, &sl.lut16, sl.mask_lo, sl.mask_hi, sl.has_nl,
                                            )
                                        }
                                    } else {
                                        hw::scan_ascii_lut(
                                            slice, &sl.lut16, sl.mask_lo, sl.mask_hi, sl.has_nl,
                                        )
                                    }
                                    #[cfg(not(target_arch = "x86_64"))]
                                    {
                                        hw::scan_ascii_lut(
                                            slice, &sl.lut16, sl.mask_lo, sl.mask_hi, sl.has_nl,
                                        )
                                    }
                                };
                                consumed += more;
                                nl += more_nl;
                            }
                            if meta.accept != NO_SYM {
                                found = true;
                                self.result = meta.accept;
                                // SAFETY: `consumed >= 1`，故 `i + consumed - 1 < len`。
                                let last_nl = if sl.has_nl
                                    && unsafe { *input_ptr.add(i + consumed - 1) } == b'\n'
                                {
                                    1
                                } else {
                                    0
                                };
                                self.token_end = Some(Len {
                                    bytes: (i + consumed - 1) as u32,
                                    rows: rows + nl - last_nl,
                                });
                            }
                            i += consumed;
                            rows += nl;
                            if sl.kind == 2 {
                                self.token_start = Len {
                                    bytes: i as u32,
                                    rows,
                                };
                            }
                            stuck = 0;
                            if has_deadline && consumed == 4096 {
                                self.pos = Len {
                                    bytes: i as u32,
                                    rows,
                                };
                                if self.check_deadline() {
                                    return false;
                                }
                                continue;
                            }
                            if i < len {
                                // SAFETY: `i < len`。
                                b = unsafe { *input_ptr.add(i) };
                                if b >= 0x80 {
                                    fast_ascii = false;
                                }
                            } else {
                                fast_ascii = false;
                            }
                        }
                    }

                    if fast_ascii {
                        let col = if direct {
                            b as usize
                        } else {
                            // SAFETY: `b < 128 == accel.ascii_class.len()`。
                            unsafe { *cls_ptr.add(b as usize) as usize }
                        };
                        // SAFETY: `meta.row_off != NO_ROW`，构造保证 `row_off + col < accel.trans.len()`。
                        let packed = unsafe { *trans_ptr.add(meta.row_off as usize + col) };
                        let kind = (packed >> 14) as u8;
                        // Mealy 融合汇态操作码（kind == 3）：前进 1 字节并直接接受目标汇状态符号，省去整轮迭代。
                        if kind == 3 {
                            i += 1;
                            rows += (b == b'\n') as u32;
                            let end_pos = Len {
                                bytes: i as u32,
                                rows,
                            };
                            self.pos = end_pos;
                            self.token_end = Some(end_pos);
                            self.result = packed & 0x3FFF;
                            return true;
                        }
                        if meta.accept != NO_SYM {
                            found = true;
                            self.result = meta.accept;
                            self.token_end = Some(Len {
                                bytes: i as u32,
                                rows,
                            });
                        }
                        if kind == 0 {
                            self.pos = Len {
                                bytes: i as u32,
                                rows,
                            };
                            return found;
                        }
                        i += 1;
                        rows += (b == b'\n') as u32;
                        if kind == 2 {
                            self.token_start = Len {
                                bytes: i as u32,
                                rows,
                            };
                        }
                        stuck = 0;
                        // 构造保证有效行内所有转移目标 `< sc`。
                        state = packed & 0x3FFF;
                        continue;
                    }
                }
            }

            // 慢路径：EOF、非 ASCII UTF-8、混合 accept 状态或超大冷状态。
            self.pos = Len {
                bytes: i as u32,
                rows,
            };
            let seg = t.find(state, self.look());
            if seg.accept != NO_SYM {
                found = true;
                self.result = seg.accept;
                self.mark_end();
            }
            let before = self.pos.bytes;
            match seg.kind() {
                1 => self.advance(false),
                2 => self.advance(true),
                _ => return found,
            }
            i = self.pos.bytes as usize;
            rows = self.pos.rows;
            if self.pos.bytes == before {
                stuck += 1;
                if stuck > 8 {
                    return found;
                }
            } else {
                stuck = 0;
            }
            let tgt = seg.target();
            if tgt as usize >= sc {
                return found;
            }
            state = tgt;
        }
    }

    #[cold]
    fn run_unaccelerated(&mut self, t: &LexTable, mut state: u16, sc: usize) -> bool {
        let mut found = false;
        let mut stuck = 0u32;
        let mut ticks = 0u32;
        loop {
            ticks = ticks.wrapping_add(1);
            if (ticks & 4095) == 0 && self.check_deadline() {
                return false;
            }
            let seg = t.find(state, self.look());
            if seg.accept != NO_SYM {
                found = true;
                self.result = seg.accept;
                self.mark_end();
            }
            let before = self.pos.bytes;
            match seg.kind() {
                1 => self.advance(false),
                2 => self.advance(true),
                _ => return found,
            }
            if self.pos.bytes == before {
                stuck += 1;
                if stuck > 8 {
                    return found;
                }
            } else {
                stuck = 0;
            }
            let tgt = seg.target();
            if tgt as usize >= sc {
                return found;
            }
            state = tgt;
        }
    }
}
