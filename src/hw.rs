//! 硬件特性动态探测与跨架构 SIMD 原语（x86-64 AVX2/SSSE3/SSE2、AArch64 NEON 与标量回退）。
//!
//! - 2-nibble `vpshufb` / `vqtbl1q_u8` 任意 128-bit ASCII 字符集自环批量扫描（Langdale & Lemire, VLDB 2019）
//! - 16-wide AVX2 / 8-wide SSE2 & NEON 排序 `u16` 稀疏符号表无分支搜索（Schlegel et al., DaMoN 2009）
//! - 32B/16B 向量化换行符索引与分隔符前瞻扫描
//!
//! 所有 SIMD 路径均严格不越过输入切片边界（可安全通过 `PROT_NONE` 保护页校验），并提供位一致标量回退。

#[cfg(target_arch = "aarch64")]
use core::arch::aarch64::*;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn has_avx2() -> bool {
    std::is_x86_feature_detected!("avx2")
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn has_ssse3() -> bool {
    std::is_x86_feature_detected!("ssse3")
}

/// 128-bit ASCII 集合的 16 字节 2-nibble 掩码表构造。
///
/// 对任意 `b < 128`：`lut16[(b & 0x0F) as usize] & (1 << (b >> 4)) != 0` 当且仅当 `b` 属于集合；
/// 对任意 `b >= 128`：`b >> 4 >= 8`，查 `BIT_LUT[8..16] == 0`，天然返回不命中。
pub(crate) fn build_ascii_lut16(mask_lo: u64, mask_hi: u64) -> [u8; 16] {
    let mut lut = [0u8; 16];
    let mut b = 0u8;
    while b < 128 {
        let hit = if b < 64 {
            (mask_lo >> b) & 1 != 0
        } else {
            (mask_hi >> (b - 64)) & 1 != 0
        };
        if hit {
            lut[(b & 0x0F) as usize] |= 1u8 << (b >> 4);
        }
        b += 1;
    }
    lut
}

/// 标量 128-bit ASCII 集合前缀扫描，返回 `(消耗字节数, 期间换行数)`。
#[inline(always)]
pub(crate) fn scan_ascii_lut_scalar(
    bytes: &[u8],
    mask_lo: u64,
    mask_hi: u64,
    count_nl: bool,
) -> (usize, u32) {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut i = 0usize;
    let mut nl = 0u32;
    if count_nl {
        while i < len {
            // SAFETY: `i < len`，`ptr.add(i)` 在 `bytes` 切片范围内。
            let b = unsafe { *ptr.add(i) };
            let m = if b < 64 {
                (mask_lo >> b) & 1
            } else if b < 128 {
                (mask_hi >> (b - 64)) & 1
            } else {
                0
            };
            if m == 0 {
                break;
            }
            nl += (b == b'\n') as u32;
            i += 1;
        }
    } else {
        while i < len {
            // SAFETY: `i < len`，`ptr.add(i)` 在 `bytes` 切片范围内。
            let b = unsafe { *ptr.add(i) };
            let m = if b < 64 {
                (mask_lo >> b) & 1
            } else if b < 128 {
                (mask_hi >> (b - 64)) & 1
            } else {
                0
            };
            if m == 0 {
                break;
            }
            i += 1;
        }
    }
    (i, nl)
}

#[cfg(target_arch = "x86_64")]
const BIT_LUT16: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];

/// x86-64 AVX2 32 字节 2-nibble `vpshufb` 任意 ASCII 集合扫描（供 AVX2 热循环零 `vzeroupper` 内联调用）。
///
/// # Safety
/// 调用方必须已通过 `has_avx2()` 确认当前 CPU 支持 AVX2。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
pub(crate) unsafe fn scan_ascii_lut_avx2(
    bytes: &[u8],
    lut16: &[u8; 16],
    mask_lo: u64,
    mask_hi: u64,
    count_nl: bool,
) -> (usize, u32) {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut p = 0usize;
    let mut nl = 0u32;

    if len >= 32 {
        // SAFETY: `lut16` 与 `BIT_LUT16` 均为 16 字节数组，且 CPU 支持 AVX2。
        let lut128 = unsafe { _mm_loadu_si128(lut16.as_ptr() as *const __m128i) };
        let bit128 = unsafe { _mm_loadu_si128(BIT_LUT16.as_ptr() as *const __m128i) };
        let v_lut = _mm256_broadcastsi128_si256(lut128);
        let v_bit_lut = _mm256_broadcastsi128_si256(bit128);
        let v_0f = _mm256_set1_epi8(0x0F);
        let v_zero = _mm256_setzero_si256();
        let v_nl = _mm256_set1_epi8(b'\n' as i8);

        while p + 32 <= len {
            // SAFETY: `p + 32 <= len`，读取 `[p, p + 32)` 完全在切片范围内。
            let v = unsafe { _mm256_loadu_si256(ptr.add(p) as *const __m256i) };
            let v_lo = _mm256_and_si256(v, v_0f);
            let v_hi = _mm256_and_si256(_mm256_srli_epi16(v, 4), v_0f);
            let v_row = _mm256_shuffle_epi8(v_lut, v_lo);
            let v_bit = _mm256_shuffle_epi8(v_bit_lut, v_hi);
            let v_hit = _mm256_and_si256(v_row, v_bit);
            let v_miss = _mm256_cmpeq_epi8(v_hit, v_zero);
            let mask = _mm256_movemask_epi8(v_miss) as u32;
            if mask == 0 {
                if count_nl {
                    let nl_m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_nl)) as u32;
                    nl += nl_m.count_ones();
                }
                p += 32;
                continue;
            }
            let k = mask.trailing_zeros() as usize;
            if count_nl && k > 0 {
                let nl_m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_nl)) as u32;
                nl += (nl_m & ((1u32 << k) - 1)).count_ones();
            }
            return (p + k, nl);
        }
    }

    if p + 16 <= len {
        // SAFETY: `p + 16 <= len`，且 AVX2 包含 SSSE3。
        let lut128 = unsafe { _mm_loadu_si128(lut16.as_ptr() as *const __m128i) };
        let bit128 = unsafe { _mm_loadu_si128(BIT_LUT16.as_ptr() as *const __m128i) };
        let v_0f = _mm_set1_epi8(0x0F);
        let v_zero = _mm_setzero_si128();
        let v = unsafe { _mm_loadu_si128(ptr.add(p) as *const __m128i) };
        let v_lo = _mm_and_si128(v, v_0f);
        let v_hi = _mm_and_si128(_mm_srli_epi16(v, 4), v_0f);
        let v_hit = _mm_and_si128(
            _mm_shuffle_epi8(lut128, v_lo),
            _mm_shuffle_epi8(bit128, v_hi),
        );
        let mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v_hit, v_zero)) as u32;
        if mask != 0 {
            let k = mask.trailing_zeros() as usize;
            if count_nl && k > 0 {
                let nl_m = _mm_movemask_epi8(_mm_cmpeq_epi8(v, _mm_set1_epi8(b'\n' as i8))) as u32;
                nl += (nl_m & ((1u32 << k) - 1)).count_ones();
            }
            return (p + k, nl);
        }
        if count_nl {
            let nl_m = _mm_movemask_epi8(_mm_cmpeq_epi8(v, _mm_set1_epi8(b'\n' as i8))) as u32;
            nl += nl_m.count_ones();
        }
        p += 16;
    }

    let (tail, tail_nl) = scan_ascii_lut_scalar(&bytes[p..], mask_lo, mask_hi, count_nl);
    (p + tail, nl + tail_nl)
}

/// x86-64 SSSE3 16 字节 2-nibble 扫描（无 AVX2 时启用）。
///
/// # Safety
/// 调用方必须已通过 `has_ssse3()` 确认当前 CPU 支持 SSSE3。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn scan_ascii_lut_ssse3(
    bytes: &[u8],
    lut16: &[u8; 16],
    mask_lo: u64,
    mask_hi: u64,
    count_nl: bool,
) -> (usize, u32) {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut p = 0usize;
    let mut nl = 0u32;

    if len >= 16 {
        // SAFETY: `lut16` 与 `BIT_LUT16` 均为 16 字节数组。
        let lut128 = unsafe { _mm_loadu_si128(lut16.as_ptr() as *const __m128i) };
        let bit128 = unsafe { _mm_loadu_si128(BIT_LUT16.as_ptr() as *const __m128i) };
        let v_0f = _mm_set1_epi8(0x0F);
        let v_zero = _mm_setzero_si128();
        let v_nl = _mm_set1_epi8(b'\n' as i8);
        while p + 16 <= len {
            // SAFETY: `p + 16 <= len`。
            let v = unsafe { _mm_loadu_si128(ptr.add(p) as *const __m128i) };
            let v_lo = _mm_and_si128(v, v_0f);
            let v_hi = _mm_and_si128(_mm_srli_epi16(v, 4), v_0f);
            let v_hit = _mm_and_si128(
                _mm_shuffle_epi8(lut128, v_lo),
                _mm_shuffle_epi8(bit128, v_hi),
            );
            let mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v_hit, v_zero)) as u32;
            if mask == 0 {
                if count_nl {
                    let nl_m = _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_nl)) as u32;
                    nl += nl_m.count_ones();
                }
                p += 16;
                continue;
            }
            let k = mask.trailing_zeros() as usize;
            if count_nl && k > 0 {
                let nl_m = _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_nl)) as u32;
                nl += (nl_m & ((1u32 << k) - 1)).count_ones();
            }
            return (p + k, nl);
        }
    }
    let (tail, tail_nl) = scan_ascii_lut_scalar(&bytes[p..], mask_lo, mask_hi, count_nl);
    (p + tail, nl + tail_nl)
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn neon_movemask_u8(m: uint8x16_t) -> u16 {
    const WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    // SAFETY: `WEIGHTS` 为 16 字节对齐/可读常量数组，AArch64 始终具备 NEON。
    unsafe {
        let w = vld1q_u8(WEIGHTS.as_ptr());
        let masked = vandq_u8(m, w);
        let lo = vaddv_u8(vget_low_u8(masked)) as u16;
        let hi = vaddv_u8(vget_high_u8(masked)) as u16;
        lo | (hi << 8)
    }
}

#[cfg(target_arch = "aarch64")]
fn scan_ascii_lut_neon(
    bytes: &[u8],
    lut16: &[u8; 16],
    mask_lo: u64,
    mask_hi: u64,
    count_nl: bool,
) -> (usize, u32) {
    const BIT_LUT: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut p = 0usize;
    let mut nl = 0u32;

    if len >= 16 {
        // SAFETY: AArch64 标配 NEON，`lut16`/`BIT_LUT` 均 16 字节，循环守卫 `p + 16 <= len`。
        unsafe {
            let v_lut = vld1q_u8(lut16.as_ptr());
            let v_bit_lut = vld1q_u8(BIT_LUT.as_ptr());
            let v_0f = vdupq_n_u8(0x0F);
            let v_zero = vdupq_n_u8(0);
            let v_nl = vdupq_n_u8(b'\n');
            while p + 16 <= len {
                let v = vld1q_u8(ptr.add(p));
                let v_lo = vandq_u8(v, v_0f);
                let v_hi = vshrq_n_u8::<4>(v);
                let v_hit = vandq_u8(vqtbl1q_u8(v_lut, v_lo), vqtbl1q_u8(v_bit_lut, v_hi));
                let v_miss = vceqq_u8(v_hit, v_zero);
                if vmaxvq_u8(v_miss) == 0 {
                    if count_nl {
                        let nl_eq = vandq_u8(vceqq_u8(v, v_nl), vdupq_n_u8(1));
                        nl += vaddvq_u8(nl_eq) as u32;
                    }
                    p += 16;
                    continue;
                }
                let mask = neon_movemask_u8(v_miss);
                let k = mask.trailing_zeros() as usize;
                if count_nl && k > 0 {
                    let nl_m = neon_movemask_u8(vceqq_u8(v, v_nl)) as u32;
                    nl += (nl_m & ((1u32 << k) - 1)).count_ones();
                }
                return (p + k, nl);
            }
        }
    }
    let (tail, tail_nl) = scan_ascii_lut_scalar(&bytes[p..], mask_lo, mask_hi, count_nl);
    (p + tail, nl + tail_nl)
}

/// 跨架构分发：扫描 `bytes` 中属于 128-bit ASCII 集合的最长前缀，返回 `(字节数, 换行数)`。
#[inline(always)]
pub(crate) fn scan_ascii_lut(
    bytes: &[u8],
    lut16: &[u8; 16],
    mask_lo: u64,
    mask_hi: u64,
    count_nl: bool,
) -> (usize, u32) {
    if bytes.len() < 16 {
        return scan_ascii_lut_scalar(bytes, mask_lo, mask_hi, count_nl);
    }
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2() {
            // SAFETY: 已确认支持 AVX2。
            return unsafe { scan_ascii_lut_avx2(bytes, lut16, mask_lo, mask_hi, count_nl) };
        }
        if has_ssse3() {
            // SAFETY: 已确认支持 SSSE3。
            return unsafe { scan_ascii_lut_ssse3(bytes, lut16, mask_lo, mask_hi, count_nl) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        return scan_ascii_lut_neon(bytes, lut16, mask_lo, mask_hi, count_nl);
    }
    #[allow(unreachable_code)]
    scan_ascii_lut_scalar(bytes, mask_lo, mask_hi, count_nl)
}

/// 在升序且末尾至少填充 16 个 `u16` 哨兵的数组中查找 `target`，返回相对下标（AVX2 热循环内联版，零 `vzeroupper`）。
///
/// # Safety
/// - `ptr` 至少可读 `len + 16` 个 `u16`；
/// - 调用方必须已确认当前 CPU 支持 AVX2。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
pub(crate) unsafe fn find_u16_sorted_padded_avx2(
    ptr: *const u16,
    len: usize,
    target: u16,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    if len == 1 {
        // SAFETY: `len == 1`，`ptr` 可读。
        return if unsafe { *ptr } == target {
            Some(0)
        } else {
            None
        };
    }
    let t = _mm256_set1_epi16(target as i16);
    if len <= 16 {
        // SAFETY: 调用方保证至少 `len + 16` 个 `u16` 可读。
        let v = unsafe { _mm256_loadu_si256(ptr as *const __m256i) };
        let mut m = _mm256_movemask_epi8(_mm256_cmpeq_epi16(v, t)) as u32;
        if len < 16 {
            m &= (1u32 << (len * 2)) - 1;
        }
        return if m != 0 {
            Some((m.trailing_zeros() >> 1) as usize)
        } else {
            None
        };
    }
    if len <= 32 {
        // SAFETY: `len > 16` 且尾部有 16 个 `u16` 哨兵，故 `0..32` 均安全可读。
        let v0 = unsafe { _mm256_loadu_si256(ptr as *const __m256i) };
        let m0 = _mm256_movemask_epi8(_mm256_cmpeq_epi16(v0, t)) as u32;
        if m0 != 0 {
            return Some((m0.trailing_zeros() >> 1) as usize);
        }
        let v1 = unsafe { _mm256_loadu_si256(ptr.add(16) as *const __m256i) };
        let mut m1 = _mm256_movemask_epi8(_mm256_cmpeq_epi16(v1, t)) as u32;
        let rem = len - 16;
        if rem < 16 {
            m1 &= (1u32 << (rem * 2)) - 1;
        }
        return if m1 != 0 {
            Some(16 + (m1.trailing_zeros() >> 1) as usize)
        } else {
            None
        };
    }
    // 无分支二分收敛到 <= 16 窗口，再单条 AVX2 `vpcmpeqw` 命中（Khuong & Morin 2017）。
    let mut base = 0usize;
    let mut size = len;
    while size > 16 {
        let half = size >> 1;
        // SAFETY: `base + half < len`。
        let mid_val = unsafe { *ptr.add(base + half) };
        if mid_val <= target {
            base += half;
            size -= half;
        } else {
            size = half;
        }
    }
    // SAFETY: `base + size <= len` 且尾部有 16 哨兵，`ptr.add(base)[0..16]` 安全可读。
    let v = unsafe { _mm256_loadu_si256(ptr.add(base) as *const __m256i) };
    let mut m = _mm256_movemask_epi8(_mm256_cmpeq_epi16(v, t)) as u32;
    if size < 16 {
        m &= (1u32 << (size * 2)) - 1;
    }
    if m != 0 {
        Some(base + (m.trailing_zeros() >> 1) as usize)
    } else {
        None
    }
}

/// x86-64 基线 SSE2 8-wide 排序 `u16` 内联查找（零函数调用、零 `vzeroupper`）。
///
/// # Safety
/// `ptr` 指向至少包含 `len + 16` 个可读 `u16` 的升序切片起始位置。
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn find_u16_sorted_padded_sse2(ptr: *const u16, len: usize, target: u16) -> Option<usize> {
    if len == 1 {
        // SAFETY: `len == 1`。
        return if unsafe { *ptr } == target {
            Some(0)
        } else {
            None
        };
    }
    // SAFETY: x86-64 基线必含 SSE2，调用方保证 `len + 16` 个 `u16` 可读。
    unsafe {
        let t = _mm_set1_epi16(target as i16);
        if len <= 8 {
            let v = _mm_loadu_si128(ptr as *const __m128i);
            let mut m = _mm_movemask_epi8(_mm_cmpeq_epi16(v, t)) as u32;
            if len < 8 {
                m &= (1u32 << (len * 2)) - 1;
            }
            return if m != 0 {
                Some((m.trailing_zeros() >> 1) as usize)
            } else {
                None
            };
        }
        if len <= 16 {
            let v0 = _mm_loadu_si128(ptr as *const __m128i);
            let m0 = _mm_movemask_epi8(_mm_cmpeq_epi16(v0, t)) as u32;
            if m0 != 0 {
                return Some((m0.trailing_zeros() >> 1) as usize);
            }
            let v1 = _mm_loadu_si128(ptr.add(8) as *const __m128i);
            let mut m1 = _mm_movemask_epi8(_mm_cmpeq_epi16(v1, t)) as u32;
            let rem = len - 8;
            if rem < 8 {
                m1 &= (1u32 << (rem * 2)) - 1;
            }
            return if m1 != 0 {
                Some(8 + (m1.trailing_zeros() >> 1) as usize)
            } else {
                None
            };
        }
        let mut base = 0usize;
        let mut size = len;
        while size > 8 {
            let half = size >> 1;
            let mid_val = *ptr.add(base + half);
            if mid_val <= target {
                base += half;
                size -= half;
            } else {
                size = half;
            }
        }
        let v = _mm_loadu_si128(ptr.add(base) as *const __m128i);
        let mut m = _mm_movemask_epi8(_mm_cmpeq_epi16(v, t)) as u32;
        if size < 8 {
            m &= (1u32 << (size * 2)) - 1;
        }
        if m != 0 {
            Some(base + (m.trailing_zeros() >> 1) as usize)
        } else {
            None
        }
    }
}

#[cfg(target_arch = "aarch64")]
unsafe fn find_u16_sorted_padded_neon(ptr: *const u16, len: usize, target: u16) -> Option<usize> {
    let mut base = 0usize;
    let mut size = len;
    while size > 8 {
        let half = size >> 1;
        // SAFETY: `base + half < len`。
        let mid_val = unsafe { *ptr.add(base + half) };
        if mid_val <= target {
            base += half;
            size -= half;
        } else {
            size = half;
        }
    }
    // SAFETY: `base + size <= len` 且尾部有 16 哨兵，`ptr.add(base)[0..8]` 安全可读。
    unsafe {
        let v = vld1q_u16(ptr.add(base));
        let eq = vreinterpretq_u8_u16(vceqq_u16(v, vdupq_n_u16(target)));
        let mut m = neon_movemask_u8(eq) as u32;
        if size < 8 {
            m &= (1u32 << (size * 2)) - 1;
        }
        if m != 0 {
            Some(base + (m.trailing_zeros() >> 1) as usize)
        } else {
            None
        }
    }
}

#[inline(always)]
pub(crate) fn find_u16_sorted_scalar(slice: &[u16], target: u16) -> Option<usize> {
    let len = slice.len();
    if len == 0 {
        return None;
    }
    let ptr = slice.as_ptr();
    let mut base = 0usize;
    let mut size = len;
    while size > 1 {
        let half = size >> 1;
        // SAFETY: `base + half < len`。
        let mid = unsafe { *ptr.add(base + half) };
        if mid <= target {
            base += half;
            size -= half;
        } else {
            size = half;
        }
    }
    // SAFETY: `base < len`。
    if unsafe { *ptr.add(base) } == target {
        Some(base)
    } else {
        None
    }
}

/// 跨架构 SIMD 稀疏符号表查找（在非 AVX2 上下文中使用零 `vzeroupper` 内联 SSE2/NEON）。
///
/// # Safety
/// `ptr` 指向至少包含 `len + 16` 个可读 `u16` 的升序切片起始位置。
#[inline(always)]
pub(crate) unsafe fn find_u16_sorted_padded(
    ptr: *const u16,
    len: usize,
    target: u16,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: x86-64 基线必含 SSE2，完全内联无跨特性 `vzeroupper` 开销；AVX2 热路径直接调用 `find_u16_sorted_padded_avx2`。
        return unsafe { find_u16_sorted_padded_sse2(ptr, len, target) };
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: 调用方保证 `len + 16` 可读。
        return unsafe { find_u16_sorted_padded_neon(ptr, len, target) };
    }
    #[allow(unreachable_code)]
    // SAFETY: 调用方保证 `len` 个 `u16` 可读。
    find_u16_sorted_scalar(unsafe { core::slice::from_raw_parts(ptr, len) }, target)
}

/// 向量化扫描 `bytes` 中所有 `\n`，将每行起始偏移（含 0）写入 `out`。
pub(crate) fn find_line_starts(bytes: &[u8], out: &mut Vec<usize>) {
    out.clear();
    out.push(0);
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2() {
            // SAFETY: 已检测支持 AVX2。
            unsafe { find_line_starts_avx2(bytes, out) };
            return;
        }
        find_line_starts_sse2(bytes, out);
        return;
    }
    #[cfg(target_arch = "aarch64")]
    {
        find_line_starts_neon(bytes, out);
        return;
    }
    #[allow(unreachable_code)]
    find_line_starts_scalar(bytes, 0, out);
}

#[inline]
fn find_line_starts_scalar(bytes: &[u8], base: usize, out: &mut Vec<usize>) {
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            out.push(base + i + 1);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn find_line_starts_avx2(bytes: &[u8], out: &mut Vec<usize>) {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let v_nl = _mm256_set1_epi8(b'\n' as i8);
    let mut p = 0usize;
    while p + 32 <= len {
        // SAFETY: `p + 32 <= len`。
        let v = unsafe { _mm256_loadu_si256(ptr.add(p) as *const __m256i) };
        let mut m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_nl)) as u32;
        while m != 0 {
            let k = m.trailing_zeros() as usize;
            out.push(p + k + 1);
            m &= m - 1;
        }
        p += 32;
    }
    find_line_starts_scalar(&bytes[p..], p, out);
}

#[cfg(target_arch = "x86_64")]
fn find_line_starts_sse2(bytes: &[u8], out: &mut Vec<usize>) {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut p = 0usize;
    // SAFETY: x86-64 基线必含 SSE2，循环守卫 `p + 16 <= len`。
    unsafe {
        let v_nl = _mm_set1_epi8(b'\n' as i8);
        while p + 16 <= len {
            let v = _mm_loadu_si128(ptr.add(p) as *const __m128i);
            let mut m = _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_nl)) as u32;
            while m != 0 {
                let k = m.trailing_zeros() as usize;
                out.push(p + k + 1);
                m &= m - 1;
            }
            p += 16;
        }
    }
    find_line_starts_scalar(&bytes[p..], p, out);
}

#[cfg(target_arch = "aarch64")]
fn find_line_starts_neon(bytes: &[u8], out: &mut Vec<usize>) {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut p = 0usize;
    // SAFETY: AArch64 标配 NEON，循环守卫 `p + 16 <= len`。
    unsafe {
        let v_nl = vdupq_n_u8(b'\n');
        while p + 16 <= len {
            let v = vld1q_u8(ptr.add(p));
            let eq = vceqq_u8(v, v_nl);
            if vmaxvq_u8(eq) != 0 {
                let mut m = neon_movemask_u8(eq);
                while m != 0 {
                    let k = m.trailing_zeros() as usize;
                    out.push(p + k + 1);
                    m &= m - 1;
                }
            }
            p += 16;
        }
    }
    find_line_starts_scalar(&bytes[p..], p, out);
}

/// 向量化查找 `bytes` 中最后一个 `\n` 的位置（用于 `Lexer::column`）。
pub(crate) fn rposition_newline(bytes: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 32 && has_avx2() {
            // SAFETY: 已检测支持 AVX2。
            return unsafe { rposition_newline_avx2(bytes) };
        }
        if bytes.len() >= 16 {
            return rposition_newline_sse2(bytes);
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if bytes.len() >= 16 {
            return rposition_newline_neon(bytes);
        }
    }
    bytes.iter().rposition(|&b| b == b'\n')
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn rposition_newline_avx2(bytes: &[u8]) -> Option<usize> {
    let ptr = bytes.as_ptr();
    let v_nl = _mm256_set1_epi8(b'\n' as i8);
    let mut p = bytes.len();
    while p >= 32 {
        p -= 32;
        // SAFETY: `p + 32 <= bytes.len()`。
        let v = unsafe { _mm256_loadu_si256(ptr.add(p) as *const __m256i) };
        let m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_nl)) as u32;
        if m != 0 {
            return Some(p + (31 - m.leading_zeros() as usize));
        }
    }
    bytes[..p].iter().rposition(|&b| b == b'\n')
}

#[cfg(target_arch = "x86_64")]
fn rposition_newline_sse2(bytes: &[u8]) -> Option<usize> {
    let ptr = bytes.as_ptr();
    let mut p = bytes.len();
    // SAFETY: x86-64 基线必含 SSE2，循环守卫 `p >= 16` 且递减后 `p + 16 <= bytes.len()`。
    unsafe {
        let v_nl = _mm_set1_epi8(b'\n' as i8);
        while p >= 16 {
            p -= 16;
            let v = _mm_loadu_si128(ptr.add(p) as *const __m128i);
            let m = _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_nl)) as u16;
            if m != 0 {
                return Some(p + (15 - m.leading_zeros() as usize));
            }
        }
    }
    bytes[..p].iter().rposition(|&b| b == b'\n')
}

#[cfg(target_arch = "aarch64")]
fn rposition_newline_neon(bytes: &[u8]) -> Option<usize> {
    let ptr = bytes.as_ptr();
    let mut p = bytes.len();
    // SAFETY: AArch64 标配 NEON，循环守卫 `p >= 16` 且递减后 `p + 16 <= bytes.len()`。
    unsafe {
        let v_nl = vdupq_n_u8(b'\n');
        while p >= 16 {
            p -= 16;
            let v = vld1q_u8(ptr.add(p));
            let eq = vceqq_u8(v, v_nl);
            if vmaxvq_u8(eq) != 0 {
                let m = neon_movemask_u8(eq);
                return Some(p + (15 - m.leading_zeros() as usize));
            }
        }
    }
    bytes[..p].iter().rposition(|&b| b == b'\n')
}

/// 向量化查找首个目标字节的相对位置（用于 `extract::line_end` 与外部扫描器行注释）。
#[inline]
pub(crate) fn find_byte(bytes: &[u8], needle: u8) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 32 && has_avx2() {
            // SAFETY: 已检测支持 AVX2。
            return unsafe { find_byte_avx2(bytes, needle) };
        }
        if bytes.len() >= 16 {
            return find_byte_sse2(bytes, needle);
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if bytes.len() >= 16 {
            return find_byte_neon(bytes, needle);
        }
    }
    bytes.iter().position(|&b| b == needle)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn find_byte_avx2(bytes: &[u8], needle: u8) -> Option<usize> {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let v_n = _mm256_set1_epi8(needle as i8);
    let mut p = 0usize;
    while p + 32 <= len {
        // SAFETY: `p + 32 <= len`。
        let v = unsafe { _mm256_loadu_si256(ptr.add(p) as *const __m256i) };
        let m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_n)) as u32;
        if m != 0 {
            return Some(p + m.trailing_zeros() as usize);
        }
        p += 32;
    }
    bytes[p..].iter().position(|&b| b == needle).map(|k| p + k)
}

#[cfg(target_arch = "x86_64")]
fn find_byte_sse2(bytes: &[u8], needle: u8) -> Option<usize> {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut p = 0usize;
    // SAFETY: x86-64 基线必含 SSE2，循环守卫 `p + 16 <= len`。
    unsafe {
        let v_n = _mm_set1_epi8(needle as i8);
        while p + 16 <= len {
            let v = _mm_loadu_si128(ptr.add(p) as *const __m128i);
            let m = _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_n)) as u32;
            if m != 0 {
                return Some(p + m.trailing_zeros() as usize);
            }
            p += 16;
        }
    }
    bytes[p..].iter().position(|&b| b == needle).map(|k| p + k)
}

#[cfg(target_arch = "aarch64")]
fn find_byte_neon(bytes: &[u8], needle: u8) -> Option<usize> {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut p = 0usize;
    // SAFETY: AArch64 标配 NEON，循环守卫 `p + 16 <= len`。
    unsafe {
        let v_n = vdupq_n_u8(needle);
        while p + 16 <= len {
            let v = vld1q_u8(ptr.add(p));
            let eq = vceqq_u8(v, v_n);
            if vmaxvq_u8(eq) != 0 {
                return Some(p + neon_movemask_u8(eq).trailing_zeros() as usize);
            }
            p += 16;
        }
    }
    bytes[p..].iter().position(|&b| b == needle).map(|k| p + k)
}

/// 批量解码小端 `u16` 切片（小端架构单次 `memcpy`，零清零初始化）。
#[inline]
pub(crate) fn decode_le_u16_vec(src: &[u8], n: usize) -> Vec<u16> {
    let byte_len = n
        .checked_mul(2)
        .expect("decode_le_u16_vec byte_len overflow");
    assert_eq!(src.len(), byte_len);
    #[cfg(target_endian = "little")]
    {
        let mut out = Vec::<u16>::with_capacity(n);
        if n > 0 {
            // SAFETY: 小端字节序下 `u16` 内存表示与 LE 字节流完全一致；上方运行时断言保证 `src.len() == n * 2`，
            // `out` 已分配 `n` 个 `u16`（`byte_len` 字节），且与 `src` 不重叠。
            unsafe {
                core::ptr::copy_nonoverlapping(src.as_ptr(), out.as_mut_ptr() as *mut u8, byte_len);
                out.set_len(n);
            }
        }
        out
    }
    #[cfg(not(target_endian = "little"))]
    {
        src.as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect()
    }
}

/// 批量解码小端 `u32` 切片（小端架构单次 `memcpy`，零清零初始化）。
#[inline]
pub(crate) fn decode_le_u32_vec(src: &[u8], n: usize) -> Vec<u32> {
    let byte_len = n
        .checked_mul(4)
        .expect("decode_le_u32_vec byte_len overflow");
    assert_eq!(src.len(), byte_len);
    #[cfg(target_endian = "little")]
    {
        let mut out = Vec::<u32>::with_capacity(n);
        if n > 0 {
            // SAFETY: 小端字节序下 `u32` 内存表示与 LE 字节流完全一致；上方运行时断言保证 `src.len() == n * 4`，
            // `out` 已分配 `n` 个 `u32`（`byte_len` 字节），且与 `src` 不重叠。
            unsafe {
                core::ptr::copy_nonoverlapping(src.as_ptr(), out.as_mut_ptr() as *mut u8, byte_len);
                out.set_len(n);
            }
        }
        out
    }
    #[cfg(not(target_endian = "little"))]
    {
        src.as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_ascii_lut_matches_scalar_all_lengths_and_bytes() {
        let mut lo = 0u64;
        let mut hi = 0u64;
        for b in *b" \t\r\n_" {
            if b < 64 {
                lo |= 1u64 << b;
            } else {
                hi |= 1u64 << (b - 64);
            }
        }
        for b in b'0'..=b'9' {
            lo |= 1u64 << b;
        }
        for b in b'a'..=b'z' {
            hi |= 1u64 << (b - 64);
        }
        let lut = build_ascii_lut16(lo, hi);

        for len in 0..=100 {
            for stop in [len, 0, 1, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65] {
                if stop > len {
                    continue;
                }
                for stopper in [b'(', b';', 0x80, 0xFF, 0x00, b'A'] {
                    let mut buf = vec![b'a'; len];
                    for (idx, x) in buf.iter_mut().enumerate() {
                        if idx % 7 == 0 {
                            *x = b'\n';
                        } else if idx % 5 == 0 {
                            *x = b' ';
                        }
                    }
                    if stop < len {
                        buf[stop] = stopper;
                    }
                    for count_nl in [false, true] {
                        let expected = scan_ascii_lut_scalar(&buf, lo, hi, count_nl);
                        let got = scan_ascii_lut(&buf, &lut, lo, hi, count_nl);
                        assert_eq!(
                            got, expected,
                            "len={len} stop={stop} stopper={stopper} nl={count_nl}"
                        );
                        #[cfg(target_arch = "x86_64")]
                        if has_ssse3() {
                            // SAFETY: 已检测支持 SSSE3。
                            let got_s3 =
                                unsafe { scan_ascii_lut_ssse3(&buf, &lut, lo, hi, count_nl) };
                            assert_eq!(
                                got_s3, expected,
                                "ssse3 len={len} stop={stop} stopper={stopper} nl={count_nl}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn find_u16_sorted_padded_matches_scalar() {
        for len in [0usize, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64, 100, 257] {
            let mut v: Vec<u16> = (0..len).map(|i| (i * 3 + 5) as u16).collect();
            let orig_len = v.len();
            v.extend_from_slice(&[0xFFFF; 16]);
            for target in [0u16, 5, 6, 8, 50, 95, 98, 200, 770, 0xFFFE, 0xFFFF] {
                let want = find_u16_sorted_scalar(&v[..orig_len], target);
                // SAFETY: `v` 尾部已附加 16 个哨兵。
                let got = unsafe { find_u16_sorted_padded(v.as_ptr(), orig_len, target) };
                assert_eq!(got, want, "len={len} target={target}");
            }
        }
    }

    #[test]
    fn newline_helpers_match_scalar() {
        for len in [0usize, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 130] {
            let mut buf = vec![b'x'; len];
            for i in (0..len).step_by(9) {
                buf[i] = b'\n';
            }
            let mut got = Vec::new();
            find_line_starts(&buf, &mut got);
            let mut want = vec![0];
            want.extend(
                buf.iter()
                    .enumerate()
                    .filter(|(_, b)| **b == b'\n')
                    .map(|(i, _)| i + 1),
            );
            assert_eq!(got, want);
            assert_eq!(
                rposition_newline(&buf),
                buf.iter().rposition(|&b| b == b'\n')
            );
            assert_eq!(find_byte(&buf, b'\n'), buf.iter().position(|&b| b == b'\n'));
            #[cfg(target_arch = "x86_64")]
            {
                let mut sse2_starts = vec![0];
                find_line_starts_sse2(&buf, &mut sse2_starts);
                assert_eq!(sse2_starts, want);
                assert_eq!(
                    rposition_newline_sse2(&buf),
                    buf.iter().rposition(|&b| b == b'\n')
                );
                assert_eq!(
                    find_byte_sse2(&buf, b'\n'),
                    buf.iter().position(|&b| b == b'\n')
                );
            }
        }
    }

    /// Linux MMU `PROT_NONE` 护卫页边界测试：将切片精确贴紧不可访问护卫页边缘，
    /// 若任意 SIMD 加载或尾部处理越界读取哪怕 1 字节，内核立即触发 SIGSEGV。
    #[cfg(target_os = "linux")]
    #[test]
    fn guard_page_zero_overread_all_simd_primitives() {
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

        // SAFETY: `getpagesize()` 无前置条件，返回系统页大小（兼容 4K/16K/64K 页）。
        let page = unsafe { getpagesize() } as usize;
        assert!(
            page >= 4096 && page.is_power_of_two(),
            "invalid page size {page}"
        );

        // SAFETY: 映射 2 个匿名页，并将第 2 页设为 PROT_NONE 护卫页；结束时 munmap 释放。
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
        assert_ne!(base, usize::MAX as *mut u8, "mmap failed");
        // SAFETY: `base.add(page)` 位于映射的第 2 页起点。
        assert_eq!(unsafe { mprotect(base.add(page), page, PROT_NONE) }, 0);

        let mut lo = 0u64;
        let mut hi = 0u64;
        for b in *b" \t\n_" {
            if b < 64 {
                lo |= 1u64 << b;
            } else {
                hi |= 1u64 << (b - 64);
            }
        }
        for b in b'a'..=b'z' {
            hi |= 1u64 << (b - 64);
        }
        let lut = build_ascii_lut16(lo, hi);

        for len in 0..=257usize {
            // SAFETY: `page - len..page` 完整落在可读写第 1 页内，紧贴护卫页边界。
            let slice = unsafe {
                let ptr = base.add(page - len);
                for k in 0..len {
                    *ptr.add(k) = if k % 17 == 16 { b'\n' } else { b'a' };
                }
                core::slice::from_raw_parts(ptr, len)
            };
            for count_nl in [false, true] {
                let want = scan_ascii_lut_scalar(slice, lo, hi, count_nl);
                assert_eq!(scan_ascii_lut(slice, &lut, lo, hi, count_nl), want);
                #[cfg(target_arch = "x86_64")]
                if has_avx2() {
                    // SAFETY: 已检查 `has_avx2()`。
                    assert_eq!(
                        unsafe { scan_ascii_lut_avx2(slice, &lut, lo, hi, count_nl) },
                        want
                    );
                }
                #[cfg(target_arch = "x86_64")]
                if has_ssse3() {
                    // SAFETY: 已检查 `has_ssse3()`。
                    assert_eq!(
                        unsafe { scan_ascii_lut_ssse3(slice, &lut, lo, hi, count_nl) },
                        want
                    );
                }
            }
            let mut starts = Vec::new();
            find_line_starts(slice, &mut starts);
            assert_eq!(starts[0], 0);
            assert_eq!(
                rposition_newline(slice),
                slice.iter().rposition(|&b| b == b'\n')
            );
            assert_eq!(
                find_byte(slice, b'\n'),
                slice.iter().position(|&b| b == b'\n')
            );
            assert_eq!(find_byte(slice, b'Z'), None);
            #[cfg(target_arch = "x86_64")]
            {
                let mut sse2_starts = vec![0];
                find_line_starts_sse2(slice, &mut sse2_starts);
                assert_eq!(sse2_starts, starts);
                assert_eq!(
                    rposition_newline_sse2(slice),
                    slice.iter().rposition(|&b| b == b'\n')
                );
                assert_eq!(
                    find_byte_sse2(slice, b'\n'),
                    slice.iter().position(|&b| b == b'\n')
                );
                assert_eq!(find_byte_sse2(slice, b'Z'), None);
            }

            if len.is_multiple_of(2) {
                let _ = decode_le_u16_vec(slice, len / 2);
            }
            if len.is_multiple_of(4) {
                let _ = decode_le_u32_vec(slice, len / 4);
            }
        }

        // 测试带 16 哨兵的 u16 有序表查找紧贴护卫页边界
        for n in [0usize, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64, 129] {
            let total_u16 = n + 16;
            let bytes = total_u16 * 2;
            // SAFETY: 偏移保持 2 字节对齐并紧贴护卫页。
            unsafe {
                let ptr = base.add(page - bytes) as *mut u16;
                for k in 0..n {
                    *ptr.add(k) = (k * 2 + 1) as u16;
                }
                for k in n..total_u16 {
                    *ptr.add(k) = u16::MAX;
                }
                let raw_slice = core::slice::from_raw_parts(ptr, n);
                for target in [0u16, 1, 3, 15, 31, 63, 257, 258, 0xFFFE, 0xFFFF] {
                    let want = find_u16_sorted_scalar(raw_slice, target);
                    assert_eq!(find_u16_sorted_padded(ptr, n, target), want);
                    #[cfg(target_arch = "x86_64")]
                    if has_avx2() {
                        assert_eq!(find_u16_sorted_padded_avx2(ptr, n, target), want);
                    }
                }
            }
        }

        // SAFETY: 释放先前 mmap 的两页映射。
        unsafe {
            munmap(base, page * 2);
        }
    }
}
