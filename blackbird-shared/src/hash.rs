//! Hashing for what must stay the same across runs, Rust versions, and
//! platforms, such as the names of cache files and the colours of artists.

/// Hashes `bytes` with FNV-1a, whose output is stable (unlike that of
/// `DefaultHasher`). Not meant to hide its input: it is unsalted and easily
/// reversed for short inputs.
pub fn stable_hash(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cache file names are derived from the hash, so a change would orphan
    /// every existing cache.
    #[test]
    fn matches_the_fnv1a_reference_values() {
        assert_eq!(stable_hash(*b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(stable_hash(*b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(stable_hash(*b"foobar"), 0x8594_4171_f739_67e8);
    }
}
