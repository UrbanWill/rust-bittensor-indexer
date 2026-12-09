//! The `subnet_identity` rows: the newest identity of each subnet.

use crate::column::{block_from_column, block_to_column, fit};
use crate::{Store, StoreError};
use bt_domain::{BlockNumber, Identities, NetUid, SubnetIdentity};
use sqlx::{PgExecutor, PgTransaction};
use std::collections::BTreeMap;

const NETUID: &str = "subnet_identity.netuid";
const UPDATED_BLOCK: &str = "subnet_identity.updated_block";

/// The writes that turn one identity set into another.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IdentityChanges {
    /// The identities that are new or differ from the old set, sorted by netuid.
    pub upserts: Vec<SubnetIdentity>,
    /// The subnets of the old set that the new set lacks, sorted.
    pub deletes: Vec<NetUid>,
}

/// The changes that turn `old` into `new`. Two identities are equal when their netuid and every
/// text field are equal.
pub fn identity_changes(old: &[SubnetIdentity], new: &[SubnetIdentity]) -> IdentityChanges {
    let old: BTreeMap<NetUid, &SubnetIdentity> = old.iter().map(|i| (i.netuid, i)).collect();
    let new: BTreeMap<NetUid, &SubnetIdentity> = new.iter().map(|i| (i.netuid, i)).collect();

    IdentityChanges {
        upserts: new
            .iter()
            .filter(|(netuid, identity)| old.get(netuid) != Some(identity))
            .map(|(_, identity)| (*identity).clone())
            .collect(),
        deletes: old
            .keys()
            .filter(|netuid| !new.contains_key(netuid))
            .copied()
            .collect(),
    }
}

/// Makes the stored set equal to the identities of `newest`, in the caller's transaction. Reads
/// the stored rows in that transaction, writes only the rows that changed with `updated_block` at
/// `newest`'s block, and deletes the rows of subnets that lost their identity. An unchanged row
/// keeps its `updated_block`. Returns the changes it wrote.
pub async fn sync_identities(
    tx: &mut PgTransaction<'_>,
    newest: &Identities,
) -> Result<IdentityChanges, StoreError> {
    let block = block_to_column(UPDATED_BLOCK, newest.state.at.number)?;
    let stored: Vec<SubnetIdentity> = read_identities(&mut **tx)
        .await?
        .into_iter()
        .map(|(_, identity)| identity)
        .collect();
    let changes = identity_changes(&stored, &newest.identities);

    if !changes.upserts.is_empty() {
        let cols = columns(&changes.upserts);
        sqlx::query!(
            "INSERT INTO subnet_identity \
                 (netuid, name, description, url, github_repo, discord, contact, logo_url, \
                  additional, updated_block) \
             SELECT *, $10 FROM UNNEST( \
                 $1::integer[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[], \
                 $7::text[], $8::text[], $9::text[]) \
             ON CONFLICT (netuid) DO UPDATE SET \
                 name = EXCLUDED.name, description = EXCLUDED.description, url = EXCLUDED.url, \
                 github_repo = EXCLUDED.github_repo, discord = EXCLUDED.discord, \
                 contact = EXCLUDED.contact, logo_url = EXCLUDED.logo_url, \
                 additional = EXCLUDED.additional, updated_block = EXCLUDED.updated_block",
            &cols.netuid,
            &cols.name as _,
            &cols.description as _,
            &cols.url as _,
            &cols.github_repo as _,
            &cols.discord as _,
            &cols.contact as _,
            &cols.logo_url as _,
            &cols.additional as _,
            block,
        )
        .execute(&mut **tx)
        .await?;
    }
    if !changes.deletes.is_empty() {
        let deletes: Vec<i32> = changes
            .deletes
            .iter()
            .map(|netuid| i32::from(netuid.get()))
            .collect();
        sqlx::query!(
            "DELETE FROM subnet_identity WHERE netuid = ANY($1::integer[])",
            &deletes,
        )
        .execute(&mut **tx)
        .await?;
    }

    Ok(changes)
}

#[derive(Default)]
struct IdentityCols {
    netuid: Vec<i32>,
    name: Vec<Option<String>>,
    description: Vec<Option<String>>,
    url: Vec<Option<String>>,
    github_repo: Vec<Option<String>>,
    discord: Vec<Option<String>>,
    contact: Vec<Option<String>>,
    logo_url: Vec<Option<String>>,
    additional: Vec<Option<String>>,
}

/// `UNNEST` pads a short array with NULL instead of failing, and every text column takes the
/// NULL.
fn columns(identities: &[SubnetIdentity]) -> IdentityCols {
    let mut cols = IdentityCols::default();
    for i in identities {
        cols.netuid.push(i32::from(i.netuid.get()));
        cols.name.push(i.name.clone());
        cols.description.push(i.description.clone());
        cols.url.push(i.url.clone());
        cols.github_repo.push(i.github_repo.clone());
        cols.discord.push(i.discord.clone());
        cols.contact.push(i.contact.clone());
        cols.logo_url.push(i.logo_url.clone());
        cols.additional.push(i.additional.clone());
    }

    let len = cols.netuid.len();
    assert!(
        [
            cols.name.len(),
            cols.description.len(),
            cols.url.len(),
            cols.github_repo.len(),
            cols.discord.len(),
            cols.contact.len(),
            cols.logo_url.len(),
            cols.additional.len(),
        ]
        .iter()
        .all(|&n| n == len),
        "subnet_identity column arrays differ in length"
    );

    cols
}

async fn read_identities<'e>(
    executor: impl PgExecutor<'e>,
) -> Result<Vec<(BlockNumber, SubnetIdentity)>, StoreError> {
    let rows = sqlx::query!(
        "SELECT netuid, name, description, url, github_repo, discord, contact, logo_url, \
             additional, updated_block \
         FROM subnet_identity ORDER BY netuid",
    )
    .fetch_all(executor)
    .await?;

    rows.into_iter()
        .map(|r| {
            let identity = SubnetIdentity {
                netuid: NetUid::new(fit(NETUID, r.netuid)?),
                name: r.name,
                github_repo: r.github_repo,
                contact: r.contact,
                url: r.url,
                discord: r.discord,
                description: r.description,
                logo_url: r.logo_url,
                additional: r.additional,
            };
            Ok((block_from_column(UPDATED_BLOCK, r.updated_block)?, identity))
        })
        .collect()
}

impl Store {
    /// Reads every `subnet_identity` row with its `updated_block`, sorted by netuid.
    pub async fn subnet_identities(
        &self,
    ) -> Result<Vec<(BlockNumber, SubnetIdentity)>, StoreError> {
        read_identities(&self.pool).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(netuid: u16, name: &str) -> SubnetIdentity {
        SubnetIdentity {
            netuid: NetUid::new(netuid),
            name: Some(name.to_owned()),
            github_repo: None,
            contact: None,
            url: None,
            discord: None,
            description: None,
            logo_url: None,
            additional: None,
        }
    }

    #[test]
    fn a_new_subnet_is_an_upsert() {
        let old = [identity(1, "one")];
        let new = [identity(1, "one"), identity(2, "two")];

        assert_eq!(
            identity_changes(&old, &new),
            IdentityChanges {
                upserts: vec![identity(2, "two")],
                deletes: vec![],
            }
        );
    }

    #[test]
    fn a_changed_field_upserts_that_subnet_only() {
        let old = [identity(1, "one"), identity(2, "two")];
        let mut changed = identity(2, "two");
        changed.additional = Some("more".to_owned());
        let new = [identity(1, "one"), changed.clone()];

        assert_eq!(
            identity_changes(&old, &new),
            IdentityChanges {
                upserts: vec![changed],
                deletes: vec![],
            }
        );
    }

    #[test]
    fn a_subnet_that_lost_its_identity_is_a_delete() {
        let old = [identity(1, "one"), identity(2, "two")];
        let new = [identity(2, "two")];

        assert_eq!(
            identity_changes(&old, &new),
            IdentityChanges {
                upserts: vec![],
                deletes: vec![NetUid::new(1)],
            }
        );
    }

    #[test]
    fn an_equal_set_changes_nothing() {
        let set = [identity(1, "one"), identity(2, "two")];

        assert_eq!(identity_changes(&set, &set), IdentityChanges::default());
    }

    #[test]
    fn the_changes_are_sorted_by_netuid_whatever_the_input_order() {
        let old = [
            identity(9, "nine"),
            identity(3, "three"),
            identity(5, "five"),
        ];
        let new = [
            identity(8, "eight"),
            identity(5, "FIVE"),
            identity(1, "one"),
        ];

        assert_eq!(
            identity_changes(&old, &new),
            IdentityChanges {
                upserts: vec![
                    identity(1, "one"),
                    identity(5, "FIVE"),
                    identity(8, "eight")
                ],
                deletes: vec![NetUid::new(3), NetUid::new(9)],
            }
        );
    }
}
