//! Real-time priority-array numbering, highest first.

/// Linux reserves `MAX_RT_PRIO` (100) for the first non-RT priority.
pub(crate) const LINUX_RT_PRIORITY_LEVELS: usize = 99;

const COMPACT_LEVELS: Option<&str> = option_env!("AX_TASK_RT_PRIORITY_LEVELS");
pub(crate) const COMPACT_RT_PRIORITIES: bool = COMPACT_LEVELS.is_some();

/// Number of slots in each per-CPU RT priority array.
pub(crate) const RT_PRIORITY_LEVELS: usize = {
    assert!(
        !COMPACT_RT_PRIORITIES || cfg!(all(target_arch = "riscv32", target_os = "none")),
        "AX_TASK_RT_PRIORITY_LEVELS requires bare-metal RV32"
    );
    match COMPACT_LEVELS {
        None => LINUX_RT_PRIORITY_LEVELS,
        Some(levels) => {
            let mut count = 0;
            let mut i = 0;
            while i < levels.len() {
                let digit = levels.as_bytes()[i];
                assert!(
                    digit.is_ascii_digit(),
                    "AX_TASK_RT_PRIORITY_LEVELS must be in 1..=99"
                );
                count = count * 10 + (digit - b'0') as usize;
                assert!(
                    count <= LINUX_RT_PRIORITY_LEVELS,
                    "AX_TASK_RT_PRIORITY_LEVELS must be in 1..=99"
                );
                i += 1;
            }
            assert!(count != 0, "AX_TASK_RT_PRIORITY_LEVELS must be in 1..=99");
            count
        }
    }
};

/// Converts a supported POSIX RT priority to its priority-array index.
/// The caller must provide a priority in `1..=RT_PRIORITY_LEVELS`.
pub(crate) const fn rt_priority_index(priority: u8) -> usize {
    assert!(priority != 0 && priority <= RT_PRIORITY_LEVELS as u8);
    (RT_PRIORITY_LEVELS as u8 - priority) as usize
}

/// Converts a priority-array index back to POSIX numbering.
pub(crate) const fn rt_priority_from_index(index: usize) -> u8 {
    assert!(index < RT_PRIORITY_LEVELS);
    RT_PRIORITY_LEVELS as u8 - index as u8
}

/// Selects the highest POSIX RT priority represented by a Linux-style bitmap.
pub(crate) fn bitmap_highest_rt_priority(bitmap: u128) -> Option<u8> {
    let index = bitmap.trailing_zeros() as usize;
    (index < RT_PRIORITY_LEVELS).then(|| rt_priority_from_index(index))
}

#[cfg(test)]
mod tests;
