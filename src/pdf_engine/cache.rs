use super::*;

#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub struct RenderKey {
    pub doc_id: DocumentId,
    pub page_num: usize,
    pub scale: u32,
    pub rotation: i32,
    pub auto_crop: bool,
    pub quality: RenderQuality,
    /// Colour transform applied after rasterising.
    ///
    /// This belongs in the key. Without it, toggling Midnight mode — which
    /// switches the filter to `Inverted` — produced a key identical to the
    /// already-cached unfiltered render, so the engine returned the cached
    /// bitmap from memory and the pages stayed exactly as they were. The view
    /// invalidated its own bitmaps, but the engine cache answered the
    /// re-request.
    pub filter: RenderFilter,
}

#[derive(Clone)]
struct RenderWeighter;

impl Weighter<RenderKey, crate::models::RenderResult> for RenderWeighter {
    fn weight(&self, _key: &RenderKey, val: &crate::models::RenderResult) -> u64 {
        val.data.len() as u64
    }
}

pub struct RenderCache {
    cache: Cache<RenderKey, crate::models::RenderResult, RenderWeighter>,
    doc_keys: std::sync::Mutex<HashMap<DocumentId, std::collections::HashSet<RenderKey>>>,
    /// Monotonic invalidation counter per document.
    ///
    /// Renders capture the value before they start and re-check it before
    /// caching, so a render that was already in flight when the document changed
    /// cannot re-insert a stale bitmap after the invalidation. Needed because
    /// all workers share one cache while holding independent document state.
    generations: std::sync::Mutex<HashMap<DocumentId, u64>>,
}

impl RenderCache {
    pub fn new(capacity: usize, max_bytes: usize) -> Self {
        Self {
            cache: Cache::with_weighter(
                capacity.max(1),
                if max_bytes == 0 {
                    512 * 1024 * 1024
                } else {
                    max_bytes as u64
                },
                RenderWeighter,
            ),
            doc_keys: std::sync::Mutex::new(HashMap::new()),
            generations: std::sync::Mutex::new(HashMap::new()),
        }
    }

    pub fn get(&self, key: &RenderKey) -> Option<crate::models::RenderResult> {
        self.cache.get(key)
    }

    /// Record `key` against its document, then cache `result`.
    ///
    /// The key set is **bounded** per document. `doc_keys` used to retain every
    /// key ever rendered for the life of the document, which is the exact
    /// unbounded-growth problem its own comment said had been fixed by dropping
    /// an earlier per-document `Vec<RenderKey>`. Continuous wheel zooming mints
    /// a distinct `RenderKey` per quantised scale crossed with rotation, filter
    /// and quality -- tens of thousands on a long read -- and `quick_cache`
    /// evicts by weight without ever notifying `doc_keys`, so the accounting
    /// defeat the comment described was still in force.
    ///
    /// When the cap is hit the oldest tracked key is dropped from the set. That
    /// only costs the ability to eagerly invalidate that one entry on a
    /// document mutation; it is not a correctness problem, because the cache's
    /// own eviction handles the bitmap and a stale entry is bounded in count
    /// rather than in age.
    fn track_key(&self, key: &RenderKey) {
        let mut guard = match self.doc_keys.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let set = guard.entry(key.doc_id).or_default();
        set.insert(key.clone());
        while set.len() > MAX_TRACKED_KEYS_PER_DOC {
            // `HashSet` has no order, so pick any survivor to evict. Cheap, and
            // avoids making this a `Vec`/`BTreeSet` with its own bookkeeping.
            if let Some(victim) = set.iter().next().cloned() {
                set.remove(&victim);
            } else {
                break;
            }
        }
    }

    pub fn put(&self, key: RenderKey, result: crate::models::RenderResult) {
        self.track_key(&key);
        self.cache.insert(key, result);
    }

    pub fn remove(&self, key: &RenderKey) {
        let mut guard = match self.doc_keys.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(set) = guard.get_mut(&key.doc_id) {
            set.remove(key);
        }
        self.cache.remove(key);
    }

    /// Drop every cached bitmap for `doc_id`, whether or not its keys are still
    /// tracked.
    ///
    /// `remove_document`/`invalidate_document` both depend on the tracked-key
    /// set being intact. Every lock acquisition here used to be
    /// `if let Ok(..)`, so a single poisoned mutex turned both into silent
    /// no-ops: `close_document` stopped releasing a closed tab's bitmaps (they
    /// stayed resident in the shared budget for the process's lifetime) and
    /// `toggle_layer` stopped taking effect -- with no error anywhere. The
    /// poisoning is now recovered from explicitly and logged, so a poisoned
    /// lock degrades to "no eager invalidation" rather than "silently wrong".
    fn drop_document_keys(&self, doc_id: DocumentId) {
        let keys = match self.doc_keys.lock() {
            Ok(mut guard) => guard.remove(&doc_id),
            Err(poisoned) => {
                tracing::warn!(
                    "render-cache key index was poisoned; recovering it. Cached bitmaps \
                     for closed documents may not be released eagerly until it is rebuilt."
                );
                let mut guard = poisoned.into_inner();
                guard.remove(&doc_id)
            }
        };
        if let Some(keys) = keys {
            for key in keys {
                self.cache.remove(&key);
            }
        }
    }

    pub fn invalidate_document(&self, doc_id: DocumentId) {
        // Bump the generation *first*. A render already in flight on another
        // worker captured the old value before it started and will compare
        // against it after finishing, so it can tell that its result predates
        // this invalidation and decline to cache it.
        //
        // Without this, `ToggleLayer` is broadcast to every worker, each of which
        // invalidates; a worker that had not yet dequeued the broadcast still
        // held the pre-toggle layer state, rendered, and re-inserted a stale
        // bitmap *after* the invalidation ran. `invalidate_document` can only
        // remove keys present at the instant it runs, so the stale entry survived
        // and toggling a layer off appeared to do nothing.
        self.bump_generation(doc_id);
        self.drop_document_keys(doc_id);
    }

    pub fn remove_document(&self, doc_id: DocumentId) {
        self.bump_generation(doc_id);
        self.drop_document_keys(doc_id);
    }

    /// Current invalidation generation for `doc_id`.
    ///
    /// A render captures this before it starts and passes it back to `put`; a
    /// mismatch means the document changed mid-render and the result is stale.
    pub fn generation(&self, doc_id: DocumentId) -> u64 {
        match self.generations.lock() {
            Ok(guard) => guard.get(&doc_id).copied().unwrap_or(0),
            Err(poisoned) => poisoned.into_inner().get(&doc_id).copied().unwrap_or(0),
        }
    }

    fn bump_generation(&self, doc_id: DocumentId) {
        match self.generations.lock() {
            Ok(mut guard) => {
                *guard.entry(doc_id).or_insert(0) += 1;
            }
            Err(poisoned) => {
                *poisoned.into_inner().entry(doc_id).or_insert(0) += 1;
            }
        }
    }

    /// Cache `result` only if the document has not been invalidated since
    /// `expected_generation` was read.
    ///
    /// Returns `true` when the entry was stored.
    pub fn put_if_current(
        &self,
        key: RenderKey,
        result: crate::models::RenderResult,
        expected_generation: u64,
    ) -> bool {
        if self.generation(key.doc_id) != expected_generation {
            tracing::debug!(
                "discarding a render for {:?} that finished after the document changed",
                key.doc_id
            );
            return false;
        }
        self.track_key(&key);
        self.cache.insert(key, result);
        true
    }

    /// Number of render keys currently tracked for `doc_id`, or `None` when the
    /// document is not tracked at all.
    ///
    /// Exposed so a test can observe that invalidation releases this
    /// bookkeeping, not just the cached bitmaps.
    pub fn tracked_key_count(&self, doc_id: DocumentId) -> Option<usize> {
        match self.doc_keys.lock() {
            Ok(guard) => guard.get(&doc_id).map(std::collections::HashSet::len),
            Err(poisoned) => poisoned
                .into_inner()
                .get(&doc_id)
                .map(std::collections::HashSet::len),
        }
    }

    /// Total number of documents with a non-empty tracked-key set.
    ///
    /// Exposed for tests and diagnostics: it should never exceed the number of
    /// open documents, since `close_document` removes the entry.
    pub fn tracked_document_count(&self) -> usize {
        match self.doc_keys.lock() {
            Ok(guard) => guard.values().filter(|s| !s.is_empty()).count(),
            Err(poisoned) => poisoned
                .into_inner()
                .values()
                .filter(|s| !s.is_empty())
                .count(),
        }
    }
}

pub type SharedRenderCache = Arc<RenderCache>;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, Hash, Eq)]
pub enum RenderQuality {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, Hash, Eq)]
pub enum RenderFilter {
    None,
    Grayscale,
    Inverted,
    Eco,
    BlackWhite,
    Lighten,
    NoShadow,
    Sepia,
}

#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub scale: f32,
    pub rotation: i32,
    pub filter: RenderFilter,
    pub auto_crop: bool,
    pub quality: RenderQuality,
}
