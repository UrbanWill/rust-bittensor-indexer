//! The `identities` job: every subnet identity at one block.

use bt_domain::{BlockRef, BlockState, Identities, NetUid, SubnetIdentity, chain_text};
use scale_decode::DecodeAsType;
use subxt::ext::frame_decode::storage::{
    decode_storage_key, decode_storage_key_values, encode_storage_key,
};

use crate::decode::{decode_declared, decode_timestamp, timestamp_key};
use crate::paging::{PAGE, read_all_pages};
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes, Item, StorageQuery, declares};

const PALLET: &str = "SubtensorModule";
const IDENTITIES: &str = "SubnetIdentitiesV3";

/// `SubnetIdentityOfV3`, with its fields named as the chain names them.
#[derive(DecodeAsType)]
struct ChainSubnetIdentity {
    subnet_name: Vec<u8>,
    github_repo: Vec<u8>,
    subnet_contact: Vec<u8>,
    subnet_url: Vec<u8>,
    discord: Vec<u8>,
    description: Vec<u8>,
    logo_url: Vec<u8>,
    additional: Vec<u8>,
}

impl ChainSubnetIdentity {
    fn into_identity(self, netuid: NetUid) -> SubnetIdentity {
        SubnetIdentity {
            netuid,
            name: chain_text(&self.subnet_name),
            github_repo: chain_text(&self.github_repo),
            contact: chain_text(&self.subnet_contact),
            url: chain_text(&self.subnet_url),
            discord: chain_text(&self.discord),
            description: chain_text(&self.description),
            logo_url: chain_text(&self.logo_url),
            additional: chain_text(&self.additional),
        }
    }
}

impl<S: BlockSource> Chain<S> {
    /// Reads every `SubnetIdentitiesV3` entry at `at`, sorted by netuid.
    ///
    /// An executing spec that does not declare the item gives no identities, never an error, as
    /// `baskets` gives no baskets without its API (D6).
    pub async fn identities(&self, at: BlockRef) -> Result<Identities, ChainError> {
        let (_, md) = self.metadata(at, Decodes::Storage).await?;
        let page = self
            .storage(at, StorageQuery::Keys(vec![timestamp_key(&md, at)?]))
            .await?;
        let ts = decode_timestamp(&md, at, &mut page.values())?;

        let mut identities = Vec::new();
        if declares(&md, Item::Storage(PALLET, IDENTITIES)) {
            let prefix = encode_storage_key(PALLET, IDENTITIES, (), &*md, md.types())
                .map_err(|e| DecodeError::state(at, Decodes::Storage, IDENTITIES, e))?;
            for (key, value) in read_all_pages(self, at, prefix, PAGE).await? {
                let identity: ChainSubnetIdentity =
                    decode_declared(&md, at, PALLET, IDENTITIES, Some(&value))?;
                let parts = decode_storage_key(PALLET, IDENTITIES, &mut &*key, &*md, md.types())
                    .map_err(|e| DecodeError::state(at, Decodes::Storage, IDENTITIES, e))?;
                let (id,) = decode_storage_key_values::<(u16,), _>(&key, &parts, md.types())
                    .map_err(|e| DecodeError::state(at, Decodes::Storage, IDENTITIES, e))?;
                identities.push(identity.into_identity(NetUid::new(id)));
            }
        }
        identities.sort_by_key(|i| i.netuid);

        Ok(Identities {
            state: BlockState { at, ts },
            identities,
        })
    }
}
