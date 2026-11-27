use alloy_primitives::U256;
use substreams::scalar::BigInt;

/// An unsigned integer as minimal big-endian bytes (`[0]` for zero). Every integer attribute and
/// balance the package emits uses this encoding.
pub(crate) fn uint_bytes(value: &BigInt) -> Vec<u8> {
    value.to_bytes_be().1
}

/// `value` as a non-negative `BigInt`.
pub(crate) fn u256_to_bigint(value: &U256) -> BigInt {
    BigInt::from_unsigned_bytes_be(&value.to_be_bytes::<32>())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::zero(BigInt::from(0), vec![0])]
    #[case::two_bytes(BigInt::from(0x0102), vec![1, 2])]
    // 1729514699 = 0x67164ccb
    #[case::from_u256(u256_to_bigint(&U256::from(1729514699u64)), vec![0x67, 0x16, 0x4c, 0xcb])]
    fn test_uint_bytes_are_minimal_big_endian(#[case] value: BigInt, #[case] expected: Vec<u8>) {
        assert_eq!(uint_bytes(&value), expected);
    }
}
