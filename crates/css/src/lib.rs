#![no_std]
//! Scalar CSS primitives. Derivation and input lineage: docs/CSS.md.
//! Keys and authentication fields use the document's byte-vector order.

mod cipher;
mod keys;
pub use keys::{KeyCache, KeyError, KeyRange, parse_key};

/// A CSS key has 40 significant bits.
pub type Key = [u8; 5];
/// A DVD pack occupies one logical sector.
pub const SECTOR_SIZE: usize = 2048;

/// Authentication calculation selected by the handshake stage.
#[derive(Clone, Copy, Debug)]
pub enum AuthKind {
    /// Drive response to the host challenge.
    Key1,
    /// Host response to the drive challenge.
    Key2,
    /// Transport obfuscation key, from KEY1 followed by KEY2.
    Bus,
}

/// Calculates an authentication key. Variant must be in 0..32.
/// # Errors
/// Returns [`KeyError::Variant`] for an invalid variant.
pub fn authenticate(kind: AuthKind, variant: u8, nonce: &[u8; 10]) -> Result<Key, KeyError> {
    if variant >= 32 {
        return Err(KeyError::Variant);
    }
    let (permutation, positions, bias) = match kind {
        AuthKind::Key1 => ([1, 5, 3, 0, 7, 4, 2, 9, 6, 8], [0, 2, 4, 5, 7], 0),
        AuthKind::Key2 => ([7, 9, 5, 2, 4, 1, 6, 0, 8, 3], [2, 4, 0, 7, 5], 0x24),
        AuthKind::Bus => ([5, 3, 8, 6, 2, 7, 9, 1, 4, 0], [5, 4, 7, 2, 0], 0x84),
    };
    let mut translated = bias;
    for (i, bit) in positions.into_iter().enumerate() {
        translated ^= ((variant >> i) & 1) << bit;
    }
    let shuffled: [u8; 10] = core::array::from_fn(|i| nonce[permutation[i]]);
    let constant = [0xf4, 0x10, 0x45, 0xa3, 0xe2];
    let seed = core::array::from_fn(|i| shuffled[i] ^ constant[i]);
    let mut stream = cipher::Stream::new(seed, true, true);
    let mut result: Key = core::array::from_fn(|i| shuffled[i + 5]);
    for round in 0..6 {
        let previous = result;
        for (i, value) in result.iter_mut().enumerate() {
            let input = cipher::auth_b(previous[i] ^ stream.next()) ^ translated;
            *value = cipher::auth_c(input) ^ if i == 0 { 0 } else { previous[i - 1] };
        }
        if matches!(round, 2 | 3) {
            // Study §4.6 prints c1 here. Drive checks resolve this as all ci;
            // see the documented discrepancy and reproducible hardware check.
            result = result.map(cipher::auth_d);
        }
        if round != 5 {
            result[0] ^= result[4];
        }
    }
    Ok(result)
}

fn decrypt_key(key: Key, encrypted: Key, invert_b: bool) -> Key {
    let mut stream = cipher::Stream::new(key, false, invert_b);
    let mask: Key = core::array::from_fn(|_| stream.next());
    let mut intermediate = [0; 5];
    for i in 1..5 {
        intermediate[i] = cipher::substitute(encrypted[i]) ^ encrypted[i - 1] ^ mask[i];
    }
    intermediate[0] = cipher::substitute(encrypted[0]) ^ intermediate[4] ^ mask[0];
    core::array::from_fn(|i| {
        cipher::substitute(intermediate[i]) ^ mask[i] ^ if i == 0 { 0 } else { intermediate[i - 1] }
    })
}

/// Decrypts one player-key-encrypted disc-key slot.
#[must_use]
pub fn decrypt_disc_key(player: Key, encrypted: Key) -> Key {
    decrypt_key(player, encrypted, false)
}
/// Decrypts a title key with a clear disc key.
#[must_use]
pub fn decrypt_title_key(disc: Key, encrypted: Key) -> Key {
    decrypt_key(disc, encrypted, true)
}

/// Finds a verified disc key in the 408 player-key slots. No key search occurs.
#[must_use]
pub fn unlock_disc_key(block: &[u8; 2048], players: &[Key]) -> Option<Key> {
    let hash: Key = block[..5].try_into().ok()?;
    for player in players {
        for slot in block[5..2045].as_chunks::<5>().0 {
            let candidate = decrypt_disc_key(*player, *slot);
            if decrypt_disc_key(candidate, hash) == candidate {
                return Some(candidate);
            }
        }
    }
    None
}

/// Returns whether a DVD MPEG-2 pack signals CSS scrambling.
#[must_use]
pub fn is_scrambled(sector: &[u8; SECTOR_SIZE]) -> bool {
    sector[..4] == [0, 0, 1, 0xba] && sector[0x14] & 0x30 != 0
}

/// Descrambles a signalled DVD pack in place. Clear sectors are unchanged.
/// The first 128 bytes stay clear, except for the scrambling control bits.
pub fn descramble(sector: &mut [u8; SECTOR_SIZE], title: Key) {
    if !is_scrambled(sector) {
        return;
    }
    let seed = core::array::from_fn(|i| title[i] ^ sector[0x54 + i]);
    let mut stream = cipher::Stream::new(seed, true, false);
    for byte in &mut sector[128..] {
        *byte = cipher::substitute(*byte) ^ stream.next();
    }
    sector[0x14] &= !0x30;
}
