//! The rows each job reads from the chain.

use crate::{
    BasketSnapshot, BlockRef, EpochDividend, NetUid, PricePoint, PriceSource, SubnetIdentity,
    SubnetRegistration, Timestamp, ValidatorSnapshot,
};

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
    /// no hotkey is among them.
    pub ran_epoch: Vec<NetUid>,
    /// The nonzero dividends of every subnet that ran an epoch at the block, sorted by netuid and
    /// then hotkey. Empty when no subnet ran one.
    pub dividends: Vec<EpochDividend>,
    /// The registration of every subnet in `NetworksAdded` except root, sorted by netuid. Empty
    /// when the block's executing spec does not declare `NetworkRegisteredAt`, and when it does
    /// not declare the items an epoch is read from.
    pub registrations: Vec<SubnetRegistration>,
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
    /// One snapshot per validator with a basket, sorted by hotkey. Empty when the block's spec has
    /// no basket runtime API.
    pub baskets: Vec<BasketSnapshot>,
}

/// The `identities` job's rows for one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identities {
    /// The block and its timestamp.
    pub state: BlockState,
    /// One identity per subnet that has one, sorted by netuid. Empty when the block's executing
    /// spec does not declare `SubnetIdentitiesV3`.
    pub identities: Vec<SubnetIdentity>,
}
