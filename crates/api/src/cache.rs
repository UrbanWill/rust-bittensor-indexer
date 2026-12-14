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

const SLOT_BYTES: usize = 256;

pub(crate) struct Bodies {
    version: Version,
    json: OnceCell<Bytes>,
    gzip: OnceCell<Bytes>,
}

pub(crate) enum Body {
    Json(Bytes),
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

pub(crate) struct ResponseCache {
    max_bytes: usize,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    slots: HashMap<Resource, Slot>,
    by_use: BTreeMap<u64, Resource>,
    uses: u64,
    bytes: usize,
}

struct Slot {
    bodies: Arc<Bodies>,
    used: u64,
    bytes: usize,
}

impl ResponseCache {
    pub(crate) fn new(max_bytes: usize) -> ResponseCache {
        ResponseCache {
            max_bytes,
            held: Mutex::default(),
        }
    }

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
        let _unread = Unread {
            cache: self,
            resource,
            bodies: &bodies,
        };
        let mut encoded_here = false;
        let json = bodies
            .json
            .get_or_try_init(|| async {
                encoded_here = true;
                let value = read().await?;
                serde_json::to_vec(&value)
                    .map(Bytes::from)
                    .map_err(|err| ApiError::Internal(Box::new(err)))
            })
            .await?;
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

    pub(crate) fn bytes(&self) -> usize {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
    }
}

struct Unread<'a> {
    cache: &'a ResponseCache,
    resource: Resource,
    bodies: &'a Arc<Bodies>,
}

impl Drop for Unread<'_> {
    fn drop(&mut self) {
        if !self.bodies.json.initialized() {
            self.cache.unread(self.resource, self.bodies);
        }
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

    fn fill(cache: &ResponseCache, resource: Resource, version: &Version, len: usize) {
        let bodies = cache.at(resource, version);
        bodies.json.set(Bytes::from(vec![b' '; len])).unwrap();
        cache.encoded(resource, &bodies);
    }

    fn fail(cache: &ResponseCache, resource: Resource, version: &Version) {
        let bodies = cache.at(resource, version);
        cache.unread(resource, &bodies);
    }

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

    #[tokio::test]
    async fn a_read_dropped_before_it_ends_leaves_no_slot_and_the_next_read_runs_again() {
        let cache = ResponseCache::new(1_000_000);
        let at = version(100);
        let mut dropped = Box::pin(cache.body(of(1), &at, false, || {
            std::future::pending::<Result<Vec<u8>, ApiError>>()
        }));
        assert!(pending_after_a_poll(dropped.as_mut()).await);
        assert_eq!(cache.bytes(), SLOT_BYTES);

        drop(dropped);

        assert_eq!(cache.bytes(), 0);
        assert!(cache.held.lock().unwrap().slots.is_empty());
        let Ok(Body::Json(json)) = cache
            .body(of(1), &version(100), false, || async { Ok(vec![7]) })
            .await
        else {
            panic!("the second read did not answer a JSON body");
        };
        assert_eq!(json, Bytes::from_static(b"[7]"));
        assert!(holds(&cache, of(1), &version(100)));
        assert_eq!(cache.bytes(), SLOT_BYTES + 3);
    }

    async fn pending_after_a_poll<F: Future + Unpin>(mut future: F) -> bool {
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::pin::Pin::new(&mut future).poll(cx).is_pending())
        })
        .await
    }

    #[test]
    fn a_cache_of_0_bytes_holds_nothing() {
        let cache = ResponseCache::new(0);

        fill(&cache, of(1), &version(100), 10);

        assert_eq!(cache.bytes(), 0);
    }
}
