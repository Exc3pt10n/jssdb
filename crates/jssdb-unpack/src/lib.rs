//! Numbers of a few bits each, one behind the other, as arrays.
//!
//! Number `i` takes the bits from `i * bits` on, the lowest first, as in the pieces of compressed columns. Taking eight
//! at once is about ten times as fast as one after the other.
//!
//! This crate exists to keep the unsafe code for that in one small place.
#![deny(unsafe_op_in_unsafe_fn)]

/// More bits do not fit the result.
pub const MAX_BITS: u32 = 32;

/// Fill `out`. `bytes` must have all of it, so at least `out.len() * bits` bits, and `bits` lie between 1 and `MAX_BITS`.
pub fn unpack(bytes: &[u8], bits: u32, out: &mut [u32]) {
    assert!((1..=MAX_BITS).contains(&bits));
    assert!(bytes.len() >= (out.len() * bits as usize).div_ceil(8));
    #[cfg(target_arch = "x86_64")]
    let done = if std::is_x86_feature_detected!("avx2") {
        // SAFETY: the CPU has AVX2.
        unsafe { avx2::unpack(bytes, bits as usize, out) }
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    rest(bytes, bits as usize, out, done);
}

/// From the number `from` on, one after the other.
fn rest(bytes: &[u8], bits: usize, out: &mut [u32], from: usize) {
    let mask = u32::MAX >> (32 - bits);
    for (i, o) in out.iter_mut().enumerate().skip(from) {
        let (at, shift) = (i * bits / 8, i * bits % 8);
        let word = match bytes.get(at..at + 8) {
            Some(w) => u64::from_le_bytes(w.try_into().expect("8 bytes")),
            None => bytes[at..].iter().rev().fold(0, |w, b| w << 8 | u64::from(*b)),
        };
        *o = (word >> shift) as u32 & mask;
    }
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use std::arch::x86_64::*;

    /// Bytes that are read at once.
    const READ: usize = 16;

    #[target_feature(enable = "avx2")]
    fn load(bytes: &[u8], at: usize) -> __m128i {
        let b: &[u8; READ] = bytes[at..at + READ].try_into().expect("so many bytes");
        // SAFETY: these are 16 bytes, which need not be aligned.
        unsafe { _mm_loadu_si128(b.as_ptr().cast()) }
    }

    /// How to put the bytes of `count` numbers from the one `first` on into words of `width` bytes each.
    /// Returns where they begin, too.
    fn places(bits: usize, first: usize, count: usize, width: usize) -> (usize, [i8; READ]) {
        let begin = first * bits / 8;
        let mut out = [0; READ];
        for (k, word) in out.chunks_exact_mut(width).take(count).enumerate() {
            let at = (first + k) * bits / 8 - begin;
            // Places behind the 16 bytes are only asked for if no bit of the number is there. They become 0.
            word.iter_mut().enumerate().for_each(|(b, p)| *p = if at + b < READ { (at + b) as i8 } else { -1 });
        }
        (begin, out)
    }

    #[target_feature(enable = "avx2")]
    fn pair(low: __m128i, high: __m128i) -> __m256i {
        _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(low), high)
    }

    /// Says how many numbers are done. The others are too close to the end of `bytes`.
    #[target_feature(enable = "avx2")]
    pub fn unpack(bytes: &[u8], bits: usize, out: &mut [u32]) -> usize {
        // Eight numbers take `bits` bytes, and none of them begins behind those.
        let all = (bytes.len().saturating_sub(READ) / bits).min(out.len() / 8);
        let eights = out.as_chunks_mut::<8>().0[..all].iter_mut().enumerate();
        // With up to 7 bits before it, a number lies within four bytes, or else within five.
        if bits <= 25 {
            let shifts: [i32; 8] = std::array::from_fn(|i| (i * bits % 8) as i32);
            let mask = _mm256_set1_epi32((u32::MAX >> (32 - bits)) as i32);
            let ((a, low), (b, high)) = (places(bits, 0, 4, 4), places(bits, 4, 4, 4));
            // SAFETY: each is an array of the size of a register.
            let (order, shifts) = unsafe {
                (pair(_mm_loadu_si128(low.as_ptr().cast()), _mm_loadu_si128(high.as_ptr().cast())), _mm256_loadu_si256(shifts.as_ptr().cast()))
            };
            for (i, o) in eights {
                let x = pair(load(bytes, i * bits + a), load(bytes, i * bits + b));
                let x = _mm256_srlv_epi32(_mm256_shuffle_epi8(x, order), shifts);
                // SAFETY: `o` is an array of the size of a register.
                unsafe { _mm256_storeu_si256(o.as_mut_ptr().cast(), _mm256_and_si256(x, mask)) };
            }
        } else {
            let mask = _mm256_set1_epi64x(i64::from(u32::MAX >> (32 - bits)));
            let parts: [_; 4] = std::array::from_fn(|p| places(bits, 2 * p, 2, 8));
            let shifts: [[i64; 4]; 2] = std::array::from_fn(|h| std::array::from_fn(|i| ((4 * h + i) * bits % 8) as i64));
            for (i, o) in eights {
                let (fours, _) = o.as_chunks_mut::<4>();
                for (h, o) in fours.iter_mut().enumerate() {
                    let ((a, low), (b, high)) = (parts[2 * h], parts[2 * h + 1]);
                    // SAFETY: each is an array of the size of a register.
                    let (order, shifts) = unsafe {
                        (pair(_mm_loadu_si128(low.as_ptr().cast()), _mm_loadu_si128(high.as_ptr().cast())), _mm256_loadu_si256(shifts[h].as_ptr().cast()))
                    };
                    let x = pair(load(bytes, i * bits + a), load(bytes, i * bits + b));
                    let x = _mm256_and_si256(_mm256_srlv_epi64(_mm256_shuffle_epi8(x, order), shifts), mask);
                    // The low halves of the four words.
                    let x = _mm256_permutevar8x32_epi32(x, _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6));
                    // SAFETY: `o` is an array of 16 bytes.
                    unsafe { _mm_storeu_si128(o.as_mut_ptr().cast(), _mm256_castsi256_si128(x)) };
                }
            }
        }
        8 * all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_width_and_length_gives_the_numbers_that_were_packed() {
        let mut x = 1u64;
        for bits in 1..=MAX_BITS {
            let want: Vec<u32> = (0..300).map(|i| {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
                // All ones now and then, which would spill over into neighbors.
                if i % 5 == 0 { u32::MAX >> (32 - bits) } else { (x >> 32) as u32 >> (32 - bits) }
            }).collect();
            for n in (0..100).chain([128, 255, 300]) {
                let mut bytes = vec![0u8; (n * bits as usize).div_ceil(8)];
                for (i, v) in want[..n].iter().enumerate() {
                    for b in (0..bits as usize).filter(|b| v >> b & 1 == 1) {
                        let at = i * bits as usize + b;
                        bytes[at / 8] |= 1 << (at % 8);
                    }
                }
                let mut slow = vec![7; n];
                rest(&bytes, bits as usize, &mut slow, 0);
                assert_eq!(slow, want[..n], "{bits} bits");
                // What follows belongs to others.
                for more in [0, 1, 15, 40] {
                    let mut bytes = bytes.clone();
                    bytes.resize(bytes.len() + more, 0xff);
                    let mut out = vec![7; n];
                    unpack(&bytes, bits, &mut out);
                    assert_eq!(out, want[..n], "{n} numbers of {bits} bits");
                }
            }
        }
    }

    #[test]
    #[should_panic]
    fn too_few_bytes_are_refused() {
        unpack(&[0; 9], 8, &mut [0; 10]);
    }
}
