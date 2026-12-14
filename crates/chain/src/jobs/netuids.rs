//! The subnets a block's state holds, which every per-subnet read starts from.

use bt_domain::{BlockRef, NetUid};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use subxt::Metadata;
use tokio::sync::OnceCell;

use crate::paging::read_map;
use crate::{BlockSource, Chain, ChainError};

const NETWORKS_ADDED: &str = "NetworksAdded";

const KEPT: usize = 32;

#[derive(Default)]
pub(crate) struct NetuidSets(Mutex<VecDeque<(BlockRef, SetCell)>>);

type SetCell = Arc<OnceCell<Vec<NetUid>>>;

impl NetuidSets {
    fn cell(&self, at: BlockRef) -> SetCell {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, cell)) = kept.iter().find(|(block, _)| *block == at) {
            return Arc::clone(cell);
        }
        if kept.len() == KEPT {
            kept.pop_front();
        }
        let cell = Arc::new(OnceCell::new());
        kept.push_back((at, Arc::clone(&cell)));
        cell
    }
}

impl<S: BlockSource> Chain<S> {
    pub(super) async fn netuids(
        &self,
        at: BlockRef,
        md: &Metadata,
    ) -> Result<Vec<NetUid>, ChainError> {
        let cell = self.netuid_sets.cell(at);
        let netuids = cell.get_or_try_init(|| self.read_netuids(at, md)).await?;
        Ok(netuids.clone())
    }

    async fn read_netuids(&self, at: BlockRef, md: &Metadata) -> Result<Vec<NetUid>, ChainError> {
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
