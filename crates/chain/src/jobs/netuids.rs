//! The subnets a block's state holds, which every per-subnet read starts from.

use bt_domain::{BlockRef, NetUid};
use subxt::Metadata;
use subxt::ext::frame_decode::storage::{
    decode_storage_key, decode_storage_key_values, encode_storage_key,
};

use crate::decode::decode_declared;
use crate::paging::{PAGE, read_all_pages};
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes};

const PALLET: &str = "SubtensorModule";
const NETWORKS_ADDED: &str = "NetworksAdded";

impl<S: BlockSource> Chain<S> {
    /// Reads the subnets in `NetworksAdded`, without root, sorted by netuid.
    pub(super) async fn netuids(
        &self,
        at: BlockRef,
        md: &Metadata,
    ) -> Result<Vec<NetUid>, ChainError> {
        let prefix = encode_storage_key(PALLET, NETWORKS_ADDED, (), md, md.types())
            .map_err(|e| DecodeError::state(at, Decodes::Storage, NETWORKS_ADDED, e))?;

        let mut netuids = Vec::new();
        for (key, value) in read_all_pages(self, at, prefix, PAGE).await? {
            let added: bool = decode_declared(md, at, PALLET, NETWORKS_ADDED, Some(&value))?;
            if !added {
                continue;
            }
            let parts = decode_storage_key(PALLET, NETWORKS_ADDED, &mut &*key, md, md.types())
                .map_err(|e| DecodeError::state(at, Decodes::Storage, NETWORKS_ADDED, e))?;
            let (id,) = decode_storage_key_values::<(u16,), _>(&key, &parts, md.types())
                .map_err(|e| DecodeError::state(at, Decodes::Storage, NETWORKS_ADDED, e))?;
            let netuid = NetUid::new(id);
            if netuid != NetUid::ROOT {
                netuids.push(netuid);
            }
        }
        netuids.sort();
        Ok(netuids)
    }
}
