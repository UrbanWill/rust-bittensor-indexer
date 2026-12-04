//! The subnets a block's state holds, which every per-subnet read starts from.

use bt_domain::{BlockRef, NetUid};
use subxt::Metadata;

use crate::paging::read_map;
use crate::{BlockSource, Chain, ChainError};

const NETWORKS_ADDED: &str = "NetworksAdded";

impl<S: BlockSource> Chain<S> {
    pub(super) async fn netuids(
        &self,
        at: BlockRef,
        md: &Metadata,
    ) -> Result<Vec<NetUid>, ChainError> {
        let networks: Vec<((u16,), bool)> = read_map(self, at, md, NETWORKS_ADDED, ()).await?;
        let mut netuids: Vec<NetUid> = networks
            .into_iter()
            .filter(|&(_, added)| added)
            .map(|((id,), _)| NetUid::new(id))
            .filter(|&netuid| netuid != NetUid::ROOT)
            .collect();
        netuids.sort();
        Ok(netuids)
    }
}
