//! Pure SDHOST status and media geometry checks shared with host tests.

pub const BLOCK: usize = 512;
pub const MAX_BLOCKS: u8 = 4;

pub(super) const RESPONSE_TIMEOUT: u32 = 1 << 8;
pub(super) const COMMAND_DONE: u32 = 1 << 2;
pub(super) const COMMAND_ERRORS: u32 = (1 << 15) | (1 << 13) | (1 << 12) | (1 << 6) | (1 << 1);
pub(super) const COMMAND_EVENTS: u32 = RESPONSE_TIMEOUT | COMMAND_DONE | COMMAND_ERRORS;
const DATA_OVER: u32 = 1 << 3;
const AUTO_STOP_DONE: u32 = 1 << 14;
const DATA_ERRORS: u32 = (1 << 11) | (1 << 10) | (1 << 9) | (1 << 7);
pub(super) const SD_EVENTS: u32 = COMMAND_EVENTS | DATA_OVER | AUTO_STOP_DONE | DATA_ERRORS;
const RX_DONE: u32 = 1 << 1;
const FATAL_BUS_ERROR: u32 = 1 << 2;
const ID_ERRORS: u32 = FATAL_BUS_ERROR | (1 << 4) | (1 << 5) | (1 << 9);
pub(super) const ID_EVENTS: u32 = RX_DONE | ID_ERRORS | (1 << 8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Busy,
    UnsupportedRevision,
    ResetTimeout,
    ClockUpdate,
    CommandTimeout,
    CommandError,
    BadInterfaceCondition,
    IoSupply,
    NoResponse,
    InvalidCard,
    Range,
    DmaMemory,
    DmaFault,
    Incomplete,
    Quarantined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardInfo {
    pub blocks: u64,
    pub block_addressed: bool,
}

pub(super) fn checked_address(info: CardInfo, lba: u64, count: u8) -> Result<u32, Error> {
    let end = lba.checked_add(u64::from(count)).ok_or(Error::Range)?;
    if !(1..=MAX_BLOCKS).contains(&count) || end > info.blocks {
        return Err(Error::Range);
    }
    let scale = if info.block_addressed {
        1
    } else {
        BLOCK as u64
    };
    u32::try_from((end - 1).checked_mul(scale).ok_or(Error::Range)?).map_err(|_| Error::Range)?;
    Ok((lba * scale) as u32)
}

/// Device-owned interrupt bits. A read can complete across several IRQs.
#[derive(Clone, Copy, Debug, Default)]
pub struct Events {
    pub(super) sd: u32,
    pub(super) idmac: u32,
}

impl Events {
    pub fn merge(&mut self, other: Self) {
        self.sd |= other.sd;
        self.idmac |= other.idmac;
    }

    pub fn is_empty(self) -> bool {
        self.sd == 0 && self.idmac == 0
    }

    pub fn failed(self) -> bool {
        self.sd & (COMMAND_ERRORS | RESPONSE_TIMEOUT | DATA_ERRORS) != 0
            || self.idmac & ID_ERRORS != 0
    }

    pub fn completed(self, count: u8) -> bool {
        let required = COMMAND_DONE | DATA_OVER | if count == 1 { 0 } else { AUTO_STOP_DONE };
        self.sd & required == required && self.idmac & RX_DONE != 0 && !self.failed()
    }

    pub(super) fn fatal_bus_error(self) -> bool {
        self.idmac & FATAL_BUS_ERROR != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_boundaries_and_address_width() {
        let card = CardInfo {
            blocks: 1 << 32,
            block_addressed: true,
        };
        assert_eq!(checked_address(card, u64::from(u32::MAX), 1), Ok(u32::MAX));
        assert_eq!(
            checked_address(card, u64::from(u32::MAX), 2),
            Err(Error::Range)
        );
        assert_eq!(checked_address(card, u64::MAX, 2), Err(Error::Range));
        assert_eq!(checked_address(card, 0, 0), Err(Error::Range));
        assert_eq!(checked_address(card, 0, MAX_BLOCKS + 1), Err(Error::Range));
        let byte_addressed = CardInfo {
            block_addressed: false,
            ..card
        };
        assert_eq!(checked_address(byte_addressed, 1, 2), Ok(512));
        assert_eq!(
            checked_address(byte_addressed, (1 << 23) - 1, 1),
            Ok(0xffff_fe00)
        );
        assert_eq!(
            checked_address(byte_addressed, (1 << 23) - 1, 2),
            Err(Error::Range)
        );
    }

    #[test]
    fn out_of_order_completion_and_late_stale_bits() {
        let mut events = Events::default();
        assert!(events.is_empty());
        events.merge(Events {
            sd: 0,
            idmac: RX_DONE,
        });
        assert!(!events.completed(1));
        events.merge(Events {
            sd: DATA_OVER | COMMAND_DONE,
            idmac: 0,
        });
        assert!(events.completed(1));
        assert!(!events.completed(4));
        events.merge(Events {
            sd: AUTO_STOP_DONE,
            idmac: 0,
        });
        assert!(events.completed(4));
        let next = Events {
            sd: AUTO_STOP_DONE,
            idmac: 0,
        };
        assert!(!next.completed(4));
        events.merge(Events {
            sd: 1 << 7,
            idmac: 0,
        });
        assert!(events.failed());
        assert!(!events.completed(4));
        assert!(
            Events {
                sd: 0,
                idmac: FATAL_BUS_ERROR
            }
            .fatal_bus_error()
        );
    }
}
