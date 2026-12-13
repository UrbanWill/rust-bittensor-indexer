//! The encoded bodies of the data routes, kept in memory.

use crate::ApiError;
use crate::resource::{Resource, Version};
use axum::body::Bytes;
use bt_domain::ToF64;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::OnceCell;

/// What a resource costs the bound apart from its bodies: its key, its version, and its places
/// in the two maps.
const SLOT_BYTES: usize = 256;

/// One answer's bodies at one version. Each is encoded once, by the first request that asks
/// for it, and a request that asks while it is being encoded waits for that one.
pub(crate) struct Bodies {
    version: Version,
    /// The JSON.
    json: OnceCell<Bytes>,
    /// The JSON, compressed with gzip.
    gzip: OnceCell<Bytes>,
}

/// The body of one answer.
pub(crate) enum Body {
    /// The JSON.
    Json(Bytes),
    /// The JSON, compressed with gzip.
    Gzip(Bytes),
}

impl Bodies {
    fn bytes(&self) -> usize {
        let encoded = |body: &OnceCell<Bytes>| body.get().map_or(0, Bytes::len);

        SLOT_BYTES
            .saturating_add(encoded(&self.json))
            .saturating_add(encoded(&self.gzip))
    }
}

/// The bodies of the resources asked for most recently, within a bound in bytes.
///
/// It holds one version of a resource. A request for another version replaces the bodies, so a
/// body is never served after the rows it was computed from changed.
pub(crate) struct ResponseCache {
    max_bytes: usize,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    slots: HashMap<Resource, Slot>,
    /// The resources by the count of `uses` at which each was last asked for.
    by_use: BTreeMap<u64, Resource>,
    uses: u64,
    bytes: usize,
}

struct Slot {
    bodies: Arc<Bodies>,
    used: u64,
    /// What the slot counts for in `Held::bytes`.
    bytes: usize,
}

impl ResponseCache {
    /// A cache that holds at most `max_bytes` of bodies, with `SLOT_BYTES` more counted for each
    /// resource. With 0 it holds nothing.
    pub(crate) fn new(max_bytes: usize) -> ResponseCache {
        ResponseCache {
            max_bytes,
            held: Mutex::default(),
        }
    }

    /// The body of `resource` at `version`, compressed with gzip when `gzip` says so. The JSON
    /// comes from the value that `read` returns, and each body is encoded once for each version.
    /// Requests for one resource at one version share one call of `read`: the first makes it,
    /// and the others wait for its body. When it fails, the next one in line makes its own.
    pub(crate) async fn body<T, F>(
        &self,
        resource: Resource,
        version: &Version,
        gzip: bool,
        read: impl FnOnce() -> F,
    ) -> Result<Body, ApiError>
    where
        T: Serialize,
        F: Future<Output = Result<T, ApiError>>,
    {
        let bodies = self.at(resource, version);
        let mut encoded_here = false;
        let read = bodies
            .json
            .get_or_try_init(|| async {
                encoded_here = true;
                let value = read().await?;
                serde_json::to_vec(&value)
                    .map(Bytes::from)
                    .map_err(|err| ApiError::Internal(Box::new(err)))
            })
            .await;
        let json = match read {
            Ok(json) => json,
            Err(err) => {
                self.unread(resource, &bodies);
                return Err(err);
            }
        };
        let body = if gzip {
            let compressed = bodies
                .gzip
                .get_or_try_init(|| async { compress(json) })
                .await?;
            Body::Gzip(compressed.clone())
        } else {
            Body::Json(json.clone())
        };
        self.encoded(resource, &bodies);
        let outcome = if encoded_here { "miss" } else { "hit" };
        metrics::counter!("bt_api_cache_answers_total", "outcome" => outcome).increment(1);
        metrics::gauge!("bt_api_cache_bytes").set(self.bytes().to_f64());

        Ok(body)
    }

    /// The bodies of `resource` at `version`. They are the held ones when those are of that
    /// version. Otherwise they are new and empty, and take the place of the held ones.
    ///
    /// New bodies count `SLOT_BYTES` at once, and push out nothing. `encoded` shrinks the cache
    /// to its bound once they hold a body, and `unread` drops them when the read fails.
    fn at(&self, resource: Resource, version: &Version) -> Arc<Bodies> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.uses = held.uses.saturating_add(1);
        let now = held.uses;
        let current = held
            .slots
            .get(&resource)
            .filter(|slot| slot.bodies.version == *version)
            .map(|slot| Arc::clone(&slot.bodies));
        let bodies = current.unwrap_or_else(|| {
            Arc::new(Bodies {
                version: version.clone(),
                json: OnceCell::new(),
                gzip: OnceCell::new(),
            })
        });
        held.put(resource, &bodies, now);

        bodies
    }

    /// Counts the bodies that `bodies` has gained since `at` returned it, and drops the
    /// resources asked for longest ago until the cache is within its bound. Does nothing when
    /// the cache no longer holds `bodies`.
    fn encoded(&self, resource: Resource, bodies: &Arc<Bodies>) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(used) = held
            .slots
            .get(&resource)
            .filter(|slot| Arc::ptr_eq(&slot.bodies, bodies))
            .map(|slot| slot.used)
        else {
            return;
        };
        held.put(resource, bodies, used);
        held.shrink_to(self.max_bytes);
    }

    /// Drops the slot of `resource` when it holds `bodies` and they have no JSON, as after a
    /// read that failed, such as for an unknown hotkey. The empty slot would count `SLOT_BYTES`
    /// against the bound, and push out bodies that were encoded.
    fn unread(&self, resource: Resource, bodies: &Arc<Bodies>) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let empty = held.slots.get(&resource).is_some_and(|slot| {
            Arc::ptr_eq(&slot.bodies, bodies) && !slot.bodies.json.initialized()
        });
        if empty && let Some(dropped) = held.slots.remove(&resource) {
            held.by_use.remove(&dropped.used);
            held.bytes = held.bytes.saturating_sub(dropped.bytes);
        }
    }

    /// The bytes the cache counts against its bound now.
    pub(crate) fn bytes(&self) -> usize {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
    }
}

fn compress(body: &[u8]) -> Result<Bytes, ApiError> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(body)
        .and_then(|()| encoder.finish())
        .map(Bytes::from)
        .map_err(|err| ApiError::Internal(Box::new(err)))
}

impl Held {
    /// Holds `bodies` for `resource`, last asked for at `used`, in the place of what was held.
    fn put(&mut self, resource: Resource, bodies: &Arc<Bodies>, used: u64) {
        let bytes = bodies.bytes();
        let slot = Slot {
            bodies: Arc::clone(bodies),
            used,
            bytes,
        };
        if let Some(old) = self.slots.insert(resource, slot) {
            self.by_use.remove(&old.used);
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.by_use.insert(used, resource);
        self.bytes = self.bytes.saturating_add(bytes);
    }

    fn shrink_to(&mut self, max_bytes: usize) {
        while self.bytes > max_bytes {
            let Some((_, longest_ago)) = self.by_use.pop_first() else {
                return;
            };
            if let Some(dropped) = self.slots.remove(&longest_ago) {
                self.bytes = self.bytes.saturating_sub(dropped.bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::{BlockNumber, Checkpoint, Hotkey, NetUid, Timestamp};
    use bt_store::Page;
    use chrono::DateTime;

    fn version(block: u32) -> Version {
        let committed = Timestamp(DateTime::UNIX_EPOCH);
        let row = |worker: &str| Checkpoint {
            worker: worker.to_owned(),
            start: None,
            start_block: BlockNumber::new(1),
            start_block_ts: None,
            last_block: BlockNumber::new(block),
            last_block_ts: Some(committed),
            target_block: Some(BlockNumber::new(block)),
            blocks_per_sec: 0.0,
            updated_at: committed,
        };
        let rows = [row("validators"), row("epochs"), row("baskets")];

        Resource::SubnetStakes(NetUid::ROOT, Page::first(100))
            .freshness(&rows, committed)
            .0
    }

    fn of(hotkey: u8) -> Resource {
        Resource::HotkeyStakes(Hotkey::new([hotkey; 32]))
    }

    /// Asks for `resource` at `version` and encodes a JSON body of `len` bytes for it, as the
    /// first request for it does.
    fn fill(cache: &ResponseCache, resource: Resource, version: &Version, len: usize) {
        let bodies = cache.at(resource, version);
        bodies.json.set(Bytes::from(vec![b' '; len])).unwrap();
        cache.encoded(resource, &bodies);
    }

    /// Asks for `resource` at `version`, and fails to read it, as a request for an unknown
    /// netuid or hotkey does.
    fn fail(cache: &ResponseCache, resource: Resource, version: &Version) {
        let bodies = cache.at(resource, version);
        cache.unread(resource, &bodies);
    }

    /// Whether the cache holds an encoded body of `resource` at `version`. It does not count as
    /// asking for the resource.
    fn holds(cache: &ResponseCache, resource: Resource, version: &Version) -> bool {
        let held = cache.held.lock().unwrap();
        held.slots
            .get(&resource)
            .is_some_and(|slot| slot.bodies.version == *version && slot.bodies.json.initialized())
    }

    #[test]
    fn a_body_is_held_for_the_version_it_was_encoded_at_and_for_no_other() {
        let cache = ResponseCache::new(1_000_000);
        fill(&cache, of(1), &version(100), 500);

        assert!(cache.at(of(1), &version(100)).json.initialized());
        assert!(!cache.at(of(1), &version(101)).json.initialized());
        assert!(!cache.at(of(1), &version(100)).json.initialized());
    }

    #[test]
    fn the_cache_counts_each_body_and_a_fixed_cost_for_each_resource() {
        let cache = ResponseCache::new(1_000_000);

        fill(&cache, of(1), &version(100), 500);
        fill(&cache, of(2), &version(100), 0);
        let bodies = cache.at(of(1), &version(100));
        bodies.gzip.set(Bytes::from(vec![b' '; 40])).unwrap();
        cache.encoded(of(1), &bodies);

        assert_eq!(cache.bytes(), 2 * SLOT_BYTES + 500 + 40);
    }

    #[test]
    fn a_new_version_of_a_resource_frees_the_bytes_of_the_old_one() {
        let cache = ResponseCache::new(1_000_000);
        fill(&cache, of(1), &version(100), 500);

        fill(&cache, of(1), &version(101), 30);

        assert_eq!(cache.bytes(), SLOT_BYTES + 30);
    }

    #[test]
    fn many_distinct_hotkeys_never_take_more_than_the_bound_and_failed_reads_take_none() {
        let max_bytes = 10 * (SLOT_BYTES + 100);
        let cache = ResponseCache::new(max_bytes);

        for hotkey in 0..=255 {
            fill(&cache, of(hotkey), &version(100), 100);
            assert!(cache.bytes() <= max_bytes, "{hotkey}: {}", cache.bytes());
        }

        for netuid in 0..1_000 {
            fail(&cache, Resource::Subnet(NetUid::new(netuid)), &version(100));
        }

        assert_eq!(cache.bytes(), max_bytes);
        let held: Vec<u8> = (0..=255)
            .filter(|&hotkey| holds(&cache, of(hotkey), &version(100)))
            .collect();
        assert_eq!(held, (246..=255).collect::<Vec<u8>>());
    }

    #[test]
    fn the_resource_asked_for_longest_ago_is_dropped_first() {
        let cache = ResponseCache::new(3 * (SLOT_BYTES + 100));
        for hotkey in [1, 2, 3] {
            fill(&cache, of(hotkey), &version(100), 100);
        }
        assert!(cache.at(of(1), &version(100)).json.initialized());

        fill(&cache, of(4), &version(100), 100);

        let held: Vec<u8> = (1..=4)
            .filter(|&hotkey| holds(&cache, of(hotkey), &version(100)))
            .collect();
        assert_eq!(held, [1, 3, 4]);
    }

    #[test]
    fn a_body_larger_than_the_bound_is_not_held() {
        let cache = ResponseCache::new(1_000);

        fill(&cache, of(1), &version(100), 5_000);

        assert_eq!(cache.bytes(), 0);
        assert!(!cache.at(of(1), &version(100)).json.initialized());
    }

    #[test]
    fn a_cache_of_0_bytes_holds_nothing() {
        let cache = ResponseCache::new(0);

        fill(&cache, of(1), &version(100), 10);

        assert_eq!(cache.bytes(), 0);
    }
}
