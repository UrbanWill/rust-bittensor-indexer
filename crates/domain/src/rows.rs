//! The rows each job reads from the chain.

use crate::{
    BasketSnapshot, BlockRef, EpochDividend, NetUid, PricePoint, PriceSource, SubnetIdentity,
    SubnetRegistration, Timestamp, ValidatorSnapshot,
};

/// What a block holds of something its spec may not declare.
///
/// A spec that does not declare an item says nothing about it. That is not an item with no
/// entry, so a writer skips an `Absent` read, and never takes it for an empty one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Declared<T> {
    /// The block's spec does not declare the item.
    Absent,
    /// What the item holds at the block, which can be nothing.
    Present(T),
}

impl<T> Declared<T> {
    /// `held` when the spec declares the item, `Absent` otherwise.
    pub fn when(declared: bool, held: T) -> Self {
        match declared {
            true => Declared::Present(held),
            false => Declared::Absent,
        }
    }

    /// What the item holds, or `None` when the spec does not declare it.
    pub fn present(&self) -> Option<&T> {
        match self {
            Declared::Absent => None,
            Declared::Present(held) => Some(held),
        }
    }

    /// What the item holds, or `None` when the spec does not declare it.
    pub fn into_present(self) -> Option<T> {
        match self {
            Declared::Absent => None,
            Declared::Present(held) => Some(held),
        }
    }
}

/// The state every job records for a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockState {
    /// The block.
    pub at: BlockRef,
    /// The block's timestamp.
    pub ts: Timestamp,
}

/// The `prices` job's rows for one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prices {
    /// The block and its timestamp.
    pub state: BlockState,
    /// Where the prices came from.
    pub source: PriceSource,
    /// One point per subnet, sorted by netuid. Empty when the block's spec has no reserves.
    pub points: Vec<PricePoint>,
}

/// The `epochs` job's rows for one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Epochs {
    /// The block and its timestamp.
    pub state: BlockState,
    /// The subnets that ran an epoch at the block, sorted by netuid. A subnet whose epoch paid
    /// no hotkey is among them. `Absent` when the block's executing spec does not declare
    /// `LastMechansimStepBlock` or `AlphaDividendsPerSubnet`, which an epoch is read from.
    pub ran_epoch: Declared<Vec<NetUid>>,
    /// The nonzero dividends of every subnet in `ran_epoch`, sorted by netuid and then hotkey.
    /// Empty when no subnet ran an epoch.
    pub dividends: Vec<EpochDividend>,
    /// The registration of every subnet in `NetworksAdded` except root, sorted by netuid.
    /// `Absent` when the block's executing spec does not declare `NetworkRegisteredAt`, and when
    /// `ran_epoch` is.
    pub registrations: Declared<Vec<SubnetRegistration>>,
}

/// The `validators` job's rows for one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Validators {
    /// The block and its timestamp.
    pub state: BlockState,
    /// The `validator` and `validator_subnet` rows of the block.
    pub snapshot: ValidatorSnapshot,
}

/// The `baskets` job's rows for one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Baskets {
    /// The block and its timestamp.
    pub state: BlockState,
    /// One snapshot per validator with a basket, sorted by hotkey. `Absent` when the spec of the
    /// block's state does not declare the basket runtime API.
    pub baskets: Declared<Vec<BasketSnapshot>>,
}

/// The `identities` job's rows for one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identities {
    /// The block and its timestamp.
    pub state: BlockState,
    /// One identity per subnet that has one, sorted by netuid. `Absent` when the block's
    /// executing spec does not declare `SubnetIdentitiesV3`.
    pub identities: Declared<Vec<SubnetIdentity>>,
}
