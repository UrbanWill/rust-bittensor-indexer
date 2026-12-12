//! Subnet registrations.

use crate::{BlockNumber, NetUid};

/// The block a subnet was registered at, as one block's state reports it.
///
/// The chain gives the netuid of a removed subnet to a new one, so a netuid names a subnet only
/// together with its registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubnetRegistration {
    /// The subnet's netuid.
    pub netuid: NetUid,
    /// `NetworkRegisteredAt` of the netuid.
    pub registered_block: BlockNumber,
}
