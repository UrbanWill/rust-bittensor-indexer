//! The runtime metadata: the spec table and metadata cache loaded at start, and the task that
//! stores each metadata a read fetched and compares its shapes with the runtime before it.

use crate::RunnerError;
use bt_chain::{
    BoxError, EVENTS, FetchedMetadata, Item, MetadataStore, READS, Runtimes, VersionTable, changes,
    decode_metadata,
};
use bt_domain::{Disposition, HasDisposition, SpecVersion};
use bt_store::Store;
use futures::future::BoxFuture;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Loads the spec table from `runtime_version`, with a metadata cache that reads from it.
///
/// An empty table, or one whose first row is in `fixtures/specs.csv`, first takes the rows of
/// that file it lacks.
pub async fn load_specs(store: &Store) -> Result<(VersionTable, Runtimes), RunnerError> {
    let seed: Vec<_> = VersionTable::seed()?.rows().collect();
    let stored = store.specs().await?;
    if stored.first().is_none_or(|first| seed.contains(first)) {
        store.insert_specs(&seed).await?;
    }
    let table = VersionTable::from_rows(store.specs().await?)?;

    Ok((table, Runtimes::from_stored(StoredInDb(store.clone()))))
}

struct StoredInDb(Store);

impl MetadataStore for StoredInDb {
    fn stored_metadata(
        &self,
        spec: SpecVersion,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, BoxError>> {
        Box::pin(async move { Ok(self.0.metadata_of(spec).await?) })
    }
}

pub(crate) async fn store_fetched_metadata(
    mut fetched: mpsc::UnboundedReceiver<FetchedMetadata>,
    store: Store,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    metrics::counter!("bt_runtime_shape_changes_total").increment(0);
    while let Some(Some(runtime)) = token.run_until_cancelled(fetched.recv()).await {
        let spec = runtime.spec;
        match store.save_metadata(spec, &runtime.metadata).await {
            Ok(()) => {
                tracing::info!(%spec, "stored the metadata of a runtime");
                if let Err(err) = report_shape_changes(&store, &runtime).await {
                    tracing::warn!(%spec, error = %err, "the shapes of a runtime were not compared");
                }
            }
            Err(err) if err.disposition() == Disposition::Retry => {
                tracing::warn!(%spec, error = %err, "the metadata of a runtime was not stored");
            }
            Err(err) => return Err(err.into()),
        }
    }

    Ok(())
}

async fn report_shape_changes(store: &Store, runtime: &FetchedMetadata) -> Result<(), RunnerError> {
    let spec = runtime.spec;
    let Some((previous, old)) = store.metadata_before(spec).await? else {
        return Ok(());
    };
    let (old, new) = match (decode_metadata(&old), decode_metadata(&runtime.metadata)) {
        (Ok(old), Ok(new)) => (old, new),
        (Err(e), _) | (_, Err(e)) => {
            tracing::warn!(%spec, %previous, error = %e, "a metadata did not decode, so no shapes were compared");
            return Ok(());
        }
    };
    let items: Vec<Item> = READS.iter().chain(EVENTS).copied().collect();
    let found = changes(&old, &new, &items);
    for (item, change) in &found {
        tracing::warn!(%spec, %previous, %item, %change, "an item the jobs read changed shape");
    }
    metrics::counter!("bt_runtime_shape_changes_total")
        .increment(u64::try_from(found.len()).unwrap_or(u64::MAX));
    Ok(())
}
