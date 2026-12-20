use bytes::Bytes;

const BLOCK: usize = 4096;

/// Deterministic, non-repeating test data: a byte at a wrong offset is always noticed.
pub fn pattern(len: usize, seed: u64) -> Bytes {
    let mut out = Vec::with_capacity(len);
    let seed_marker = mix(seed ^ 0x2545_F491_4F6C_DD1D);
    let mut index: u64 = 0;
    while out.len() < len {
        let mut block = [0u8; BLOCK];
        // The first word is an injective function of the block index, so two aligned
        // blocks can never be equal, whatever the rest of the bytes look like.
        block[..8].copy_from_slice(&(index ^ seed_marker).to_le_bytes());
        let mut state = seed ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x51C1_B727_220A_95F3;
        for chunk in block[8..].chunks_exact_mut(8) {
            chunk.copy_from_slice(&next_u64(&mut state).to_le_bytes());
        }
        let take = (len - out.len()).min(BLOCK);
        out.extend_from_slice(&block[..take]);
        index += 1;
    }
    Bytes::from(out)
}

fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    mix(*state)
}

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
