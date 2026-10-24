// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! The five bytes a Spectrum stores behind a number typed into a program line.
//!
//! The ROM does not round the decimal to the nearest value its floating point holds.
//! DEC-TO-FP (2C9B in "The Complete Spectrum ROM Disassembly") builds the number with
//! its own calculator: the whole part as ten times what came before plus the next
//! digit, each digit after the point times a tenth that is divided by ten again for
//! every digit, an exponent as multiplications or divisions by squared powers of ten.
//! Every step rounds as the calculator's addition, multiply and division do, so `.1`
//! comes out as `7D 4C CC CC CC` and `.5` as `7F 7F FF FF FF`, a little under a half.
//! This is that arithmetic, step for step, for the numbers a literal can make: none of
//! them is negative, so the sign is always clear.

/// A number on the calculator's stack: a whole number's short form,
/// `00 00 lo hi 00`, or floating point, an exponent and four bytes of mantissa.
pub(super) type Fp = [u8; 5];

/// The ROM's report 6, Number too big.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TooBig;

const fn small(n: u16) -> Fp {
    [0, 0, n as u8, (n >> 8) as u8, 0]
}

const TEN: Fp = small(10);
const ZERO: Fp = [0; 5];

/// The whole number a short form holds.
fn whole(x: &Fp) -> u16 {
    u16::from_le_bytes([x[2], x[3]])
}

/// A positive mantissa, top bit set, under its exponent.
fn pack(exp: u8, m: u32) -> Fp {
    let b = m.to_be_bytes();
    [exp, b[0] & 0x7f, b[1], b[2], b[3]]
}

/// The exponent and the mantissa with its top bit back, after RE-STACK (3297) has
/// made a short form floating point, which is exact. Zero is `(0, 0)`.
fn unpack(x: &Fp) -> (u8, u32) {
    if x[0] != 0 {
        return (x[0], u32::from_be_bytes([x[1] | 0x80, x[2], x[3], x[4]]));
    }
    let n = whole(x);
    if n == 0 {
        return (0, 0);
    }
    let shift = n.leading_zeros();
    (0x80 + 16 - shift as u8, u32::from(n) << (16 + shift))
}

/// SHIFT-FP (2FDD): `m`, with `top` as the byte above it, moved `n` bits right.
/// The last bit to fall off is added back in, and more than 32 bits leave nothing.
fn shift_fp(top: u8, m: u32, n: u8) -> u32 {
    if n == 0 {
        return m;
    }
    if n > 32 {
        return 0;
    }
    let v = u64::from(top) << 32 | u64::from(m);
    // A mantissa that rounds up past all ones is cleared, which ADD-BACK's caller does too.
    ((v >> n) as u32).wrapping_add(((v >> (n - 1)) & 1) as u32)
}

/// What addition, multiply and division end in (3155): the mantissa moved up until
/// its top bit is set, taking the bits of `guard` in behind it, then rounded up when
/// the guard's next bit is set. An exponent that runs down to nothing on the way
/// leaves the smallest number there is, or zero.
fn normalise(mut exp: u8, mut m: u32, mut guard: u8) -> Result<Fp, TooBig> {
    for _ in 0..32 {
        if m & 0x8000_0000 != 0 {
            if guard & 0x80 != 0 {
                m = m.wrapping_add(1);
                if m == 0 {
                    m = 0x8000_0000;
                    exp = exp.checked_add(1).ok_or(TooBig)?;
                }
            }
            return Ok(pack(exp, m));
        }
        m = m << 1 | u32::from(guard >> 7);
        guard = guard.rotate_left(1);
        exp = exp.wrapping_sub(1);
        if exp == 0 {
            return Ok(smallest(0, m));
        }
    }
    // Thirty-two shifts and still no top bit: the ROM gives up with zero.
    Ok(ZERO)
}

/// Where the exponent ran out (3157): 2^-128 if the mantissa's top bit is set
/// under an exponent of 0, zero otherwise.
fn smallest(exp: u8, m: u32) -> Fp {
    if exp == 0 && m & 0x8000_0000 != 0 {
        pack(1, 0x8000_0000)
    } else {
        ZERO
    }
}

/// The exponent of a product or a quotient (313D), from the first step's result
/// and carry: the ROM's own sequence of rotations, which also says whether the
/// result is too big, or too small and so goes to [`smallest`] (the carry it hands
/// on). `negative` is the sign flag the first step left, `top` whether the
/// mantissa's top bit is already set.
fn scale(mut a: u8, mut carry: bool, negative: bool, top: bool) -> Result<(u8, bool), TooBig> {
    // RLA, CCF, RRA
    let out = a & 0x80 != 0;
    a = a << 1 | u8::from(carry);
    carry = !out;
    let out = a & 1 != 0;
    a = a >> 1 | u8::from(carry) << 7;
    carry = out;
    if negative {
        if !carry {
            return Err(TooBig);
        }
        carry = false;
    }
    a = a.wrapping_add(1);
    if a == 0 && !carry && top {
        return Err(TooBig);
    }
    Ok((a, carry))
}

/// Normalising a product or a quotient, or [`smallest`] where its exponent ran out.
fn finish(scaled: (u8, bool), m: u32, guard: u8) -> Result<Fp, TooBig> {
    match scaled {
        (exp, true) => Ok(smallest(exp, m)),
        (exp, false) => normalise(exp, m, guard),
    }
}

/// addition (3014): two short forms add as whole numbers while the sum fits;
/// otherwise the smaller operand is moved down to the larger one's exponent,
/// rounding on the last bit it loses, and the sum is normalised.
pub(super) fn add(a: Fp, b: Fp) -> Result<Fp, TooBig> {
    if a[0] == 0 && b[0] == 0 {
        if let Some(n) = whole(&a).checked_add(whole(&b)) {
            return Ok(small(n));
        }
    }
    let (a, b) = (unpack(&a), unpack(&b));
    // On equal exponents the second counts as the larger, as at 304F.
    let ((exp, big), (low, little)) = if b.0 >= a.0 { (b, a) } else { (a, b) };
    let sum = u64::from(big) + u64::from(shift_fp(0, little, exp - low));
    if sum >> 32 == 0 {
        return normalise(exp, sum as u32, 0);
    }
    let exp = exp.checked_add(1).ok_or(TooBig)?;
    normalise(exp, shift_fp(1, sum as u32, 1), 0)
}

/// multiply (30CA): two short forms multiply as whole numbers while the product
/// fits; otherwise the mantissas' 64-bit product is cut to its top 32 bits and
/// rounded on the byte below them.
pub(super) fn multiply(a: Fp, b: Fp) -> Result<Fp, TooBig> {
    if a[0] == 0 && b[0] == 0 {
        if let Some(n) = whole(&a).checked_mul(whole(&b)) {
            return Ok(small(n));
        }
    }
    let ((ea, x), (eb, y)) = (unpack(&a), unpack(&b));
    if ea == 0 || eb == 0 {
        return Ok(ZERO);
    }
    let p = u64::from(x) * u64::from(y);
    let (mut sum, carry) = ea.overflowing_add(eb);
    // An exponent sum of exactly 256 drops its carry (3138).
    let carry = carry && sum != 0;
    sum = sum.wrapping_sub(1);
    let hi = (p >> 32) as u32;
    finish(scale(sum, !carry, sum & 0x80 != 0, hi & 0x8000_0000 != 0)?, hi, (p >> 24) as u8)
}

/// division (31AF): always in floating point, the quotient 32 bits of restoring
/// division with two more trial subtractions behind it as the guard; the second of
/// those is made without moving the remainder up, so it never succeeds, and a
/// quotient that needs moving up one place is in effect cut rather than rounded.
pub(super) fn divide(a: Fp, b: Fp) -> Result<Fp, TooBig> {
    let ((ea, x), (eb, y)) = (unpack(&a), unpack(&b));
    if eb == 0 {
        return Err(TooBig);
    }
    if ea == 0 {
        return Ok(ZERO);
    }
    let y = u64::from(y);
    let mut r = u64::from(x);
    let trial = |r: &mut u64| {
        let fits = *r >= y;
        if fits {
            *r -= y;
        }
        fits
    };
    let mut q = u32::from(trial(&mut r));
    for _ in 1..32 {
        r <<= 1;
        q = q << 1 | u32::from(trial(&mut r));
    }
    r <<= 1;
    let c33 = trial(&mut r);
    let c34 = trial(&mut r);
    let guard = u8::from(c33) << 7 | u8::from(c34) << 6 | (q >> 26) as u8;
    let (diff, borrow) = ea.overflowing_sub(eb);
    finish(scale(diff, borrow, diff & 0x80 != 0, q & 0x8000_0000 != 0)?, q, guard)
}

/// The five bytes DEC-TO-FP (2C9B) makes of a decimal number as it is typed: digits,
/// a point, more digits, and an exponent after `e` or `E` with or without a sign.
/// `None` where the ROM reports Number too big.
pub(super) fn dec_to_fp(text: &[u8]) -> Option<Fp> {
    let digit = |c: u8| small(u16::from(c - b'0'));
    let mut at = 0;
    // INT-TO-FP (2D3B): ten times what came before, plus the digit.
    let mut x = ZERO;
    while let Some(&c @ b'0'..=b'9') = text.get(at) {
        x = add(digit(c), multiply(x, TEN).ok()?).ok()?;
        at += 1;
    }
    if text.get(at) == Some(&b'.') {
        at += 1;
        let mut tenth = small(1);
        while let Some(&c @ b'0'..=b'9') = text.get(at) {
            tenth = divide(tenth, TEN).ok()?;
            x = add(x, multiply(digit(c), tenth).ok()?).ok()?;
            at += 1;
        }
    }
    if !matches!(text.get(at), Some(b'e' | b'E')) {
        return Some(x);
    }
    at += 1;
    let negative = text.get(at) == Some(&b'-');
    if matches!(text.get(at), Some(b'+' | b'-')) {
        at += 1;
    }
    // The exponent has to fit a byte and stay below 128.
    let mut n = 0u32;
    while let Some(&c @ b'0'..=b'9') = text.get(at) {
        n = (n * 10 + u32::from(c - b'0')).min(128);
        at += 1;
    }
    if n > 127 {
        return None;
    }
    e_to_fp(x, n as u8, negative)
}

/// E-TO-FP (2D4F): `x` times or divided by ten to the `n`, one power of ten for each
/// bit of `n`, squaring the power as it goes.
fn e_to_fp(mut x: Fp, mut n: u8, negative: bool) -> Option<Fp> {
    let mut power = TEN;
    loop {
        if n & 1 != 0 {
            x = if negative { divide(x, power) } else { multiply(x, power) }.ok()?;
        }
        n >>= 1;
        if n == 0 {
            return Some(x);
        }
        power = multiply(power, power).ok()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Fp {
        let v: Vec<u8> = (0..10).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect();
        v.try_into().unwrap()
    }

    /// What the ROM itself gave, run on these operands.
    #[test]
    fn the_calculator_rounds_as_the_rom_does() {
        let cases = [
            (divide as fn(Fp, Fp) -> Result<Fp, TooBig>, "0000010000", "00000a0000", "7d4ccccccc"),
            (multiply, "f97fffe88f", "7d7fff789a", "f67fff6129"),
            (add, "ce7fffd8a3", "0164000000", "ce7fffd8a3"),
            (multiply, "0100000001", "1b06839eb9", "0000000000"),
        ];
        for (op, a, b, want) in cases {
            assert_eq!(op(hex(a), hex(b)), Ok(hex(want)), "{a} {b}");
        }
        assert_eq!(divide(small(1), ZERO), Err(TooBig));
    }

    #[test]
    fn typed_numbers_are_what_the_rom_makes_of_them() {
        for (text, want) in [
            ("1", "0000010000"),
            ("1000", "0000e80300"),
            (".1", "7d4ccccccc"),
            (".5", "7f7fffffff"),
            (".25", "7e7fffffff"),
            (".375", "7f3fffffff"),
            (".02", "7b23d70a3d"),
            ("7.2", "8366666666"),
            ("1.5", "8140000000"),
            ("1e3", "0000e80300"),
            ("1.5e-3", "77449ba5e3"),
            ("3.14159", "82490fcf81"),
        ] {
            assert_eq!(dec_to_fp(text.as_bytes()), Some(hex(want)), "{text}");
        }
        assert_eq!(dec_to_fp(b"1e200"), None);
        assert_eq!(dec_to_fp(b"1e39"), None);
    }
}
