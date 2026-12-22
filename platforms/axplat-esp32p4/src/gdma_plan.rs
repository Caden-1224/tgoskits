//! Bounds for the two-descriptor AHB GDMA SRAM copy.

/// Maximum length in one descriptor, with byte data bursts disabled.
pub const DESCRIPTOR_LIMIT: usize = 4095;
/// Capacity of each exclusively owned on-chip buffer window.
pub const CAPACITY: usize = 4608;

/// Invalid source/destination range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RangeError {
    Length,
    Address,
    Overlap,
}

/// The hardware's segments. Intermediate segments keep the next start aligned.
pub(crate) fn plan(src: usize, dst: usize, len: usize) -> Result<[usize; 2], RangeError> {
    if len == 0 || len > CAPACITY {
        return Err(RangeError::Length);
    }
    let src_end = src.checked_add(len).ok_or(RangeError::Address)?;
    let dst_end = dst.checked_add(len).ok_or(RangeError::Address)?;
    if src % 4 != 0 || dst % 4 != 0 {
        return Err(RangeError::Address);
    }
    if src < dst_end && dst < src_end {
        return Err(RangeError::Overlap);
    }
    if len <= DESCRIPTOR_LIMIT {
        Ok([len, 0])
    } else {
        let first = DESCRIPTOR_LIMIT & !3;
        Ok([first, len - first])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_length_and_address() {
        assert_eq!(plan(0, 0x2000, 0), Err(RangeError::Length));
        assert_eq!(plan(0, 0x2000, CAPACITY + 1), Err(RangeError::Length));
        assert_eq!(plan(0, usize::MAX & !3, 4), Err(RangeError::Address));
        assert_eq!(plan(1, 0x2000, 1), Err(RangeError::Address));
    }

    #[test]
    fn excludes_overlap_but_accepts_adjacent_ranges() {
        assert_eq!(plan(0, 0, 4), Err(RangeError::Overlap));
        assert_eq!(plan(0, 4, 5), Err(RangeError::Overlap));
        assert_eq!(plan(4, 0, 5), Err(RangeError::Overlap));
        assert_eq!(plan(0, 4, 4), Ok([4, 0]));
    }

    #[test]
    fn segments_at_the_actual_descriptor_limit() {
        for (len, expected) in [
            (1, [1, 0]),
            (4094, [4094, 0]),
            (4095, [4095, 0]),
            (4096, [4092, 4]),
            (4133, [4092, 41]),
            (CAPACITY, [4092, 516]),
        ] {
            assert_eq!(plan(0, 0x2000, len), Ok(expected));
        }
    }
}
