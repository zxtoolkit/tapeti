// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! Bit-stream helpers for the data window's Drop / Add / Shift operations.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitData {
    pub data: Vec<u8>,
    /// Used bits in the last byte (1-8); ignored when data is empty.
    pub used_bits: u8,
}

pub fn total_bits(d: &BitData) -> usize {
    if d.data.is_empty() {
        return 0;
    }
    (d.data.len() - 1) * 8 + d.used_bits.clamp(1, 8) as usize
}

pub fn get_bit(d: &[u8], i: usize) -> u8 {
    (d[i >> 3] >> (7 - (i & 7))) & 1
}

/// Build a byte array from a bit provider.
pub fn from_bits(n: usize, bit: impl Fn(usize) -> u8) -> BitData {
    let len = n.div_ceil(8);
    let mut out = vec![0u8; len];
    for i in 0..n {
        if bit(i) != 0 {
            out[i >> 3] |= 0x80 >> (i & 7);
        }
    }
    let used = if n == 0 { 8 } else { n - (len - 1) * 8 };
    BitData { data: out, used_bits: used as u8 }
}

pub fn drop_bits(d: &BitData, n: usize) -> BitData {
    let total = total_bits(d).saturating_sub(n);
    from_bits(total, |i| get_bit(&d.data, i))
}

pub fn add_bits(d: &BitData, n: usize) -> BitData {
    let before = total_bits(d);
    from_bits(before + n, |i| if i < before { get_bit(&d.data, i) } else { 0 })
}

pub fn shift_left_bits(d: &BitData, n: usize) -> BitData {
    let total = total_bits(d).saturating_sub(n);
    from_bits(total, |i| get_bit(&d.data, i + n))
}

pub fn shift_right_bits(d: &BitData, n: usize) -> BitData {
    let before = total_bits(d);
    from_bits(before + n, |i| if i < n { 0 } else { get_bit(&d.data, i - n) })
}

/// Concatenate several bit streams: the data window's "view selected as one".
pub fn join_bits(parts: &[BitData]) -> BitData {
    let lens: Vec<usize> = parts.iter().map(total_bits).collect();
    let total: usize = lens.iter().sum();
    from_bits(total, |mut i| {
        let mut k = 0;
        while k < parts.len() && i >= lens[k] {
            i -= lens[k];
            k += 1;
        }
        get_bit(&parts[k].data, i)
    })
}

/// Reverse the bits of every byte.
pub fn flip_bytes(d: &[u8]) -> Vec<u8> {
    d.iter().map(|b| b.reverse_bits()).collect()
}

/// The usual turbo loader encryption, SpeedLock's among them: what ends up in
/// memory is `(loaded byte XOR x) + y`.
///
/// ```text
/// LD   A,x
/// XOR  L            ; the byte just loaded
/// ADD  A,y
/// LD   (IX+0),A
/// ```
pub fn decrypt_bytes(d: &[u8], xor: u8, add: u8) -> Vec<u8> {
    d.iter().map(|b| (b ^ xor).wrapping_add(add)).collect()
}

/// The other way: the bytes a tape must hold for the loader to store these.
pub fn encrypt_bytes(d: &[u8], xor: u8, add: u8) -> Vec<u8> {
    d.iter().map(|b| b.wrapping_sub(add) ^ xor).collect()
}

/// The values the SpeedLock versions use unless a game changes them.
pub const CRYPT_PRESETS: [(&str, u8, u8); 2] = [("SpeedLock 2/3", 0x98, 0x0b), ("SpeedLock 4-7", 0xc1, 0x11)];

/// The values the first pure data block of a group named like "SpeedLock N block M" was
/// encrypted with: [`crypt_key_for`] block 1.
pub fn crypt_preset_for(name: &str) -> Option<(u8, u8)> {
    crypt_key_for(name, 1)
}

/// The values the `nth` pure data block (counted from 1) of a group named like "SpeedLock N
/// block M" was encrypted with.
///
/// A name ending in "(XOR C1, ADD 11)" carries the values a decoder read off the loader's own
/// bytes, and "(XOR C1, ADD 11; from 5: XOR 5A, ADD 11)" those from each pure data block on
/// where the loader changed them; such values win over the version's. Otherwise versions 2 and
/// 3 share one preset, 4 to 7 the other; as in Taper, a "2.5" group is read as version 3 and a
/// "3.5" group as version 6. Version 1 does not encrypt, and a name without a version it knows
/// matches nothing. Returns `None` rather than guess: decrypting with the wrong values still
/// looks like data, which is worse than leaving it alone.
pub fn crypt_key_for(name: &str, nth: usize) -> Option<(u8, u8)> {
    let rest = name.trim_start().to_ascii_lowercase();
    let rest = rest.strip_prefix("speedlock")?.trim_start();
    let version = rest.split_whitespace().next()?;
    if let Some(keys) = rest.rsplit_once('(').and_then(|(_, s)| crypt_keys(s.strip_suffix(')')?)) {
        let from = keys.iter().rev().find(|(from, _)| *from <= nth).or(keys.first());
        return from.map(|(_, key)| *key);
    }
    match version {
        "2" | "2.5" | "3" => Some((CRYPT_PRESETS[0].1, CRYPT_PRESETS[0].2)),
        "3.5" | "4" | "5" | "6" | "7" => Some((CRYPT_PRESETS[1].1, CRYPT_PRESETS[1].2)),
        _ => None,
    }
}

/// The keys a group name's suffix `keys` carries, lower-cased and without its brackets: "xor
/// c1, add 11", then any number of "; from N: xor 5a, add 11", each with the pure data block it
/// applies from; `None` where it reads otherwise.
fn crypt_keys(keys: &str) -> Option<Vec<(usize, (u8, u8))>> {
    let pair = |s: &str| {
        let (xor, add) = s.trim().split_once(',')?;
        let hex = |s: &str, word: &str| u8::from_str_radix(s.trim().strip_prefix(word)?.trim(), 16).ok();
        Some((hex(xor, "xor")?, hex(add, "add")?))
    };
    let mut segments = keys.split(';');
    let mut out = vec![(1, pair(segments.next()?)?)];
    for segment in segments {
        let (from, key) = segment.trim().strip_prefix("from")?.split_once(':')?;
        let from: usize = from.trim().parse().ok()?;
        out.push((from, pair(key)?));
    }
    Some(out)
}
