// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Shared Keccak and SHA-3 sponge functions.

/// A Keccak-f[1600] sponge with `rate` bytes, domain byte `suffix`, and `out_len` output bytes.
pub(crate) fn keccak_sponge(rate: usize, suffix: u8, out_len: usize, data: &[u8]) -> Vec<u8> {
    let mut state = [0u64; 25];
    let absorb = |absorb_state: &mut [u64; 25], block: &[u8]| {
        for (lane, chunk) in absorb_state.iter_mut().zip(block.chunks(8)) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            *lane ^= u64::from_le_bytes(word);
        }
        keccak::Keccak::new().with_f1600(|f1600| f1600(absorb_state));
    };
    let (blocks, remainder) = data.split_at(data.len() - data.len() % rate);
    for block in blocks.chunks(rate) {
        absorb(&mut state, block);
    }
    let mut last = vec![0u8; rate];
    last[..remainder.len()].copy_from_slice(remainder);
    last[remainder.len()] ^= suffix;
    last[rate - 1] ^= 0x80;
    absorb(&mut state, &last);
    state
        .iter()
        .flat_map(|lane| lane.to_le_bytes())
        .take(out_len)
        .collect()
}

/// The SHA3-256 digest, with the SHA-3 domain separation byte.
pub(crate) fn sha3_256(data: &[u8]) -> Vec<u8> {
    keccak_sponge(136, 0x06, 32, data)
}
