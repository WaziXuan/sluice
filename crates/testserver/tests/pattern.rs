//! `pattern`: deterministic test data whose aligned 4 KiB blocks never repeat.

use std::collections::HashSet;

use sluice_testserver::pattern;

#[test]
fn same_arguments_give_same_bytes() {
    let a = pattern(100_000, 7);
    let b = pattern(100_000, 7);
    assert_eq!(a, b);
}

#[test]
fn different_seeds_give_different_bytes() {
    let a = pattern(4096, 1);
    let b = pattern(4096, 2);
    assert_ne!(a, b);
}

#[test]
fn length_is_exact() {
    for len in [0usize, 1, 7, 4095, 4096, 4097, 12_345] {
        assert_eq!(pattern(len, 3).len(), len, "len {len}");
    }
}

#[test]
fn longer_pattern_extends_shorter_with_same_seed() {
    let short = pattern(5000, 9);
    let long = pattern(20_000, 9);
    assert_eq!(long[..short.len()], short[..]);
}

#[test]
fn aligned_4k_blocks_are_all_different() {
    let data = pattern(4096 * 64, 42);
    let mut blocks = HashSet::new();
    for block in data.chunks_exact(4096) {
        assert!(blocks.insert(block.to_vec()), "duplicate 4 KiB block");
    }
    assert_eq!(blocks.len(), 64);
}

#[test]
fn every_byte_position_is_deterministic_and_not_constant() {
    let data = pattern(4096 * 3, 5);
    let unique: HashSet<u8> = data.iter().copied().collect();
    assert!(
        unique.len() > 200,
        "pattern looks too repetitive: {} distinct byte values",
        unique.len()
    );
}

#[test]
fn moving_one_byte_changes_what_is_at_that_offset() {
    let a = pattern(8192, 11);
    let b = pattern(8192, 12);
    // A shifted comparison must not accidentally match: offset 100 in one differs from offset 101 in the other.
    assert_ne!(&a[100..200], &b[101..201]);
}
