//! Durable, exact-revision relationship storage backed by LMDB.

use std::collections::HashMap;
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::str;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use heed::types::Bytes;
use heed::{Database, Env, EnvOpenOptions, RoTxn, RwTxn, WithTls};
use weave_core::{
    AuthIr, EntityRef, EvaluationError, InputError, Mutation, Name, RelationshipReader,
    RelationshipSnapshot, RelationshipTuple, Revision, TenantId,
};

const SCHEMA_VERSION: u64 = 1;
const LIVE: u64 = u64::MAX;
const DEFAULT_MAX_READERS: u32 = 512;
const DEFAULT_MAP_SIZE_64_BIT: usize = 1 << 40;
const DEFAULT_MAP_SIZE_32_BIT: usize = 1 << 30;
const CACHE_SHARDS: usize = 64;

const LATEST_REVISION: &[u8] = b"latest_revision";
const NEXT_SYMBOL: &[u8] = b"next_symbol";
const VERSION: &[u8] = b"schema_version";

type RawDatabase = Database<Bytes, Bytes>;

/// LMDB environment sizing and concurrency options.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LmdbOptions {
    map_size: usize,
    max_readers: u32,
}

impl LmdbOptions {
    /// Creates safe, high-throughput defaults.
    ///
    /// LMDB reserves the map as sparse virtual address space; it does not
    /// eagerly allocate this amount on disk.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            map_size: if usize::BITS == 64 {
                DEFAULT_MAP_SIZE_64_BIT
            } else {
                DEFAULT_MAP_SIZE_32_BIT
            },
            max_readers: DEFAULT_MAX_READERS,
        }
    }

    /// Sets the maximum LMDB map size in bytes.
    #[must_use]
    pub const fn map_size(mut self, map_size: usize) -> Self {
        self.map_size = map_size;
        self
    }

    /// Sets the number of simultaneous reader slots.
    #[must_use]
    pub const fn max_readers(mut self, max_readers: u32) -> Self {
        self.max_readers = max_readers;
        self
    }

    /// Returns the configured map size.
    #[must_use]
    pub const fn configured_map_size(self) -> usize {
        self.map_size
    }

    /// Returns the configured reader limit.
    #[must_use]
    pub const fn configured_max_readers(self) -> u32 {
        self.max_readers
    }
}

impl Default for LmdbOptions {
    fn default() -> Self {
        Self::new()
    }
}

/// Failure while opening or mutating an LMDB store.
#[derive(Debug)]
pub enum LmdbError {
    /// A tuple does not conform to the compiled model.
    InvalidTuple(InputError),
    /// An LMDB operation failed.
    Database(heed::Error),
    /// The persisted schema is incompatible with this crate.
    IncompatibleSchema(u64),
    /// Persisted bytes are malformed.
    CorruptData(&'static str),
    /// The revision counter cannot advance further.
    RevisionExhausted,
    /// An option is outside LMDB's valid range.
    InvalidOption(&'static str),
    /// The storage directory could not be created.
    Io(std::io::Error),
}

impl Display for LmdbError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTuple(error) => Display::fmt(error, formatter),
            Self::Database(error) => write!(formatter, "LMDB operation failed: {error}"),
            Self::IncompatibleSchema(version) => write!(
                formatter,
                "LMDB schema version {version} is incompatible with version {SCHEMA_VERSION}"
            ),
            Self::CorruptData(message) => write!(formatter, "LMDB data is corrupt: {message}"),
            Self::RevisionExhausted => formatter.write_str("relationship revision exhausted"),
            Self::InvalidOption(message) => formatter.write_str(message),
            Self::Io(error) => write!(formatter, "LMDB directory error: {error}"),
        }
    }
}

impl Error for LmdbError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidTuple(error) => Some(error),
            Self::Database(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::IncompatibleSchema(_)
            | Self::CorruptData(_)
            | Self::RevisionExhausted
            | Self::InvalidOption(_) => None,
        }
    }
}

impl From<InputError> for LmdbError {
    fn from(error: InputError) -> Self {
        Self::InvalidTuple(error)
    }
}

impl From<heed::Error> for LmdbError {
    fn from(error: heed::Error) -> Self {
        Self::Database(error)
    }
}

impl From<std::io::Error> for LmdbError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Copy)]
struct Databases {
    forward: RawDatabase,
    reverse: RawDatabase,
    live_tuples: RawDatabase,
    resource_history: RawDatabase,
    live_resources: RawDatabase,
    symbols_by_hash: RawDatabase,
    symbols_by_id: RawDatabase,
    metadata: RawDatabase,
}

struct SymbolCache {
    by_text: [RwLock<HashMap<String, u64>>; CACHE_SHARDS],
    by_id: [RwLock<HashMap<u64, Arc<str>>>; CACHE_SHARDS],
}

impl Default for SymbolCache {
    fn default() -> Self {
        Self {
            by_text: std::array::from_fn(|_| RwLock::new(HashMap::new())),
            by_id: std::array::from_fn(|_| RwLock::new(HashMap::new())),
        }
    }
}

/// A thread-safe, durable relationship store with exact revision history.
pub struct LmdbStore {
    path: PathBuf,
    env: Env,
    databases: Databases,
    latest: AtomicU64,
    symbols: Box<SymbolCache>,
}

impl LmdbStore {
    /// Opens or creates a store using high-throughput safe defaults.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LmdbError> {
        Self::open_with_options(path, LmdbOptions::default())
    }

    /// Opens or creates a store with explicit map and reader sizing.
    pub fn open_with_options(
        path: impl AsRef<Path>,
        options: LmdbOptions,
    ) -> Result<Self, LmdbError> {
        if options.map_size == 0 {
            return Err(LmdbError::InvalidOption(
                "LMDB map size must be greater than zero",
            ));
        }
        if options.max_readers == 0 {
            return Err(LmdbError::InvalidOption(
                "LMDB max readers must be greater than zero",
            ));
        }

        let path = path.as_ref().to_path_buf();
        std::fs::create_dir_all(&path)?;
        let mut env_options = EnvOpenOptions::new();
        env_options
            .map_size(options.map_size)
            .max_dbs(16)
            .max_readers(options.max_readers);

        // SAFETY: this crate owns the environment configuration for this path
        // and never opens it with incompatible flags. Safe durability flags are
        // intentionally retained: no WRITE_MAP, NO_SYNC, or MAP_ASYNC.
        let env = unsafe { env_options.open(&path)? };
        let databases = Self::open_databases(&env)?;
        let read_txn = env.read_txn()?;
        let latest = read_u64(&databases.metadata, &read_txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        drop(read_txn);

        Ok(Self {
            path,
            env,
            databases,
            latest: AtomicU64::new(latest),
            symbols: Box::new(SymbolCache::default()),
        })
    }

    fn open_databases(env: &Env) -> Result<Databases, LmdbError> {
        let mut txn = env.write_txn()?;
        let databases = Databases {
            forward: env.create_database(&mut txn, Some("forward"))?,
            reverse: env.create_database(&mut txn, Some("reverse"))?,
            live_tuples: env.create_database(&mut txn, Some("live_tuples"))?,
            resource_history: env.create_database(&mut txn, Some("resource_history"))?,
            live_resources: env.create_database(&mut txn, Some("live_resources"))?,
            symbols_by_hash: env.create_database(&mut txn, Some("symbols_by_hash"))?,
            symbols_by_id: env.create_database(&mut txn, Some("symbols_by_id"))?,
            metadata: env.create_database(&mut txn, Some("metadata"))?,
        };

        match read_u64(&databases.metadata, &txn, VERSION)? {
            Some(SCHEMA_VERSION) => {}
            Some(version) => return Err(LmdbError::IncompatibleSchema(version)),
            None => {
                put_u64(&databases.metadata, &mut txn, VERSION, SCHEMA_VERSION)?;
                put_u64(&databases.metadata, &mut txn, LATEST_REVISION, 0)?;
                put_u64(&databases.metadata, &mut txn, NEXT_SYMBOL, 1)?;
            }
        }
        txn.commit()?;
        Ok(databases)
    }

    /// Returns the directory containing the LMDB files.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns LMDB's current logical map size.
    pub fn map_size(&self) -> Result<usize, LmdbError> {
        Ok(self.env.info().map_size)
    }

    /// Forces durable data and metadata synchronization.
    pub fn sync(&self) -> Result<(), LmdbError> {
        self.env.force_sync()?;
        Ok(())
    }

    /// Validates and commits an entire mutation batch atomically.
    pub fn write(&self, model: &AuthIr, mutations: &[Mutation]) -> Result<Revision, LmdbError> {
        for mutation in mutations {
            model.validate_tuple(mutation.tuple())?;
        }

        let mut txn = self.env.write_txn()?;
        let persisted = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        let next = persisted
            .checked_add(1)
            .ok_or(LmdbError::RevisionExhausted)?;
        let mut next_symbol = read_u64(&self.databases.metadata, &txn, NEXT_SYMBOL)?
            .ok_or(LmdbError::CorruptData("next symbol is missing"))?;
        let mut committed_symbols = Vec::new();
        let mut changed = false;

        for mutation in mutations {
            let tuple = mutation.tuple();
            match mutation {
                Mutation::Touch(_) => {
                    let ids = self.intern_tuple(
                        &mut txn,
                        tuple,
                        &mut next_symbol,
                        &mut committed_symbols,
                    )?;
                    changed |= self.touch(&mut txn, ids, next)?;
                }
                Mutation::Delete(_) => {
                    if let Some(ids) = self.lookup_tuple(&txn, tuple)? {
                        changed |= self.delete(&mut txn, ids, next)?;
                    }
                }
            }
        }

        if !changed {
            return Ok(Revision::from_u64(persisted));
        }

        put_u64(&self.databases.metadata, &mut txn, LATEST_REVISION, next)?;
        put_u64(&self.databases.metadata, &mut txn, NEXT_SYMBOL, next_symbol)?;
        txn.commit()?;
        self.latest.store(next, Ordering::Release);
        self.cache_committed_symbols(committed_symbols);
        Ok(Revision::from_u64(next))
    }

    fn touch(&self, txn: &mut RwTxn<'_>, ids: TupleIds, revision: u64) -> Result<bool, LmdbError> {
        let live_key = ids.live_key();
        if self.databases.live_tuples.get(txn, &live_key)?.is_some() {
            return Ok(false);
        }

        let history_key = ids.history_key(revision);
        let reverse_key = ids.reverse_key(revision);
        put_u64(&self.databases.forward, txn, &history_key, LIVE)?;
        put_u64(&self.databases.reverse, txn, &reverse_key, LIVE)?;
        put_u64(&self.databases.live_tuples, txn, &live_key, revision)?;

        let resource_key = ids.resource_key();
        match self.databases.live_resources.get(txn, &resource_key)? {
            Some(value) => {
                let (count, created) = decode_pair(value)?;
                let next_count = count
                    .checked_add(1)
                    .ok_or(LmdbError::CorruptData("resource tuple count overflowed"))?;
                put_pair(
                    &self.databases.live_resources,
                    txn,
                    &resource_key,
                    next_count,
                    created,
                )?;
            }
            None => {
                put_pair(
                    &self.databases.live_resources,
                    txn,
                    &resource_key,
                    1,
                    revision,
                )?;
                let resource_history = ids.resource_history_key(revision);
                put_u64(
                    &self.databases.resource_history,
                    txn,
                    &resource_history,
                    LIVE,
                )?;
            }
        }
        Ok(true)
    }

    fn delete(&self, txn: &mut RwTxn<'_>, ids: TupleIds, revision: u64) -> Result<bool, LmdbError> {
        let live_key = ids.live_key();
        let Some(created) = read_u64(&self.databases.live_tuples, txn, &live_key)? else {
            return Ok(false);
        };

        put_u64(
            &self.databases.forward,
            txn,
            &ids.history_key(created),
            revision,
        )?;
        put_u64(
            &self.databases.reverse,
            txn,
            &ids.reverse_key(created),
            revision,
        )?;
        self.databases.live_tuples.delete(txn, &live_key)?;

        let resource_key = ids.resource_key();
        let value = self
            .databases
            .live_resources
            .get(txn, &resource_key)?
            .ok_or(LmdbError::CorruptData("live resource count is missing"))?;
        let (count, resource_created) = decode_pair(value)?;
        match count {
            0 => return Err(LmdbError::CorruptData("resource tuple count is zero")),
            1 => {
                self.databases.live_resources.delete(txn, &resource_key)?;
                put_u64(
                    &self.databases.resource_history,
                    txn,
                    &ids.resource_history_key(resource_created),
                    revision,
                )?;
            }
            _ => put_pair(
                &self.databases.live_resources,
                txn,
                &resource_key,
                count - 1,
                resource_created,
            )?,
        }
        Ok(true)
    }

    fn intern_tuple(
        &self,
        txn: &mut RwTxn<'_>,
        tuple: &RelationshipTuple,
        next_symbol: &mut u64,
        committed: &mut Vec<(String, u64)>,
    ) -> Result<TupleIds, LmdbError> {
        Ok(TupleIds {
            tenant: self.intern_symbol(txn, tuple.tenant().as_str(), next_symbol, committed)?,
            resource_kind: self.intern_symbol(
                txn,
                tuple.resource().kind().as_str(),
                next_symbol,
                committed,
            )?,
            resource_id: self.intern_symbol(txn, tuple.resource().id(), next_symbol, committed)?,
            relation: self.intern_symbol(txn, tuple.relation().as_str(), next_symbol, committed)?,
            subject_kind: self.intern_symbol(
                txn,
                tuple.subject().kind().as_str(),
                next_symbol,
                committed,
            )?,
            subject_id: self.intern_symbol(txn, tuple.subject().id(), next_symbol, committed)?,
            subject_relation: match tuple.subject().relation() {
                Some(relation) => {
                    self.intern_symbol(txn, relation.as_str(), next_symbol, committed)?
                }
                None => 0,
            },
        })
    }

    fn lookup_tuple(
        &self,
        txn: &RwTxn<'_>,
        tuple: &RelationshipTuple,
    ) -> Result<Option<TupleIds>, LmdbError> {
        let Some(tenant) = self.lookup_symbol(txn, tuple.tenant().as_str())? else {
            return Ok(None);
        };
        let Some(resource_kind) = self.lookup_symbol(txn, tuple.resource().kind().as_str())? else {
            return Ok(None);
        };
        let Some(resource_id) = self.lookup_symbol(txn, tuple.resource().id())? else {
            return Ok(None);
        };
        let Some(relation) = self.lookup_symbol(txn, tuple.relation().as_str())? else {
            return Ok(None);
        };
        let Some(subject_kind) = self.lookup_symbol(txn, tuple.subject().kind().as_str())? else {
            return Ok(None);
        };
        let Some(subject_id) = self.lookup_symbol(txn, tuple.subject().id())? else {
            return Ok(None);
        };
        let subject_relation = match tuple.subject().relation() {
            Some(value) => {
                let Some(id) = self.lookup_symbol(txn, value.as_str())? else {
                    return Ok(None);
                };
                id
            }
            None => 0,
        };
        Ok(Some(TupleIds {
            tenant,
            resource_kind,
            resource_id,
            relation,
            subject_kind,
            subject_id,
            subject_relation,
        }))
    }

    fn intern_symbol(
        &self,
        txn: &mut RwTxn<'_>,
        text: &str,
        next_symbol: &mut u64,
        committed: &mut Vec<(String, u64)>,
    ) -> Result<u64, LmdbError> {
        if let Some(id) = self.cached_id(text) {
            return Ok(id);
        }
        let hash = blake3::hash(text.as_bytes());
        let existing = self.databases.symbols_by_hash.get(txn, hash.as_bytes())?;
        let mut bucket = existing.map_or_else(Vec::new, ToOwned::to_owned);
        if let Some(id) = find_symbol(&bucket, text)? {
            return Ok(id);
        }
        let id = *next_symbol;
        *next_symbol = next_symbol
            .checked_add(1)
            .ok_or(LmdbError::CorruptData("symbol identifier overflowed"))?;
        append_symbol(&mut bucket, id, text)?;
        self.databases
            .symbols_by_hash
            .put(txn, hash.as_bytes(), &bucket)?;
        self.databases
            .symbols_by_id
            .put(txn, &id.to_be_bytes(), text.as_bytes())?;
        committed.push((text.to_owned(), id));
        Ok(id)
    }

    fn lookup_symbol(&self, txn: &RoTxn<'_>, text: &str) -> Result<Option<u64>, LmdbError> {
        if let Some(id) = self.cached_id(text) {
            return Ok(Some(id));
        }
        let hash = blake3::hash(text.as_bytes());
        let Some(bucket) = self.databases.symbols_by_hash.get(txn, hash.as_bytes())? else {
            return Ok(None);
        };
        let found = find_symbol(bucket, text)?;
        if let Some(id) = found {
            self.cache_symbol(text.to_owned(), id);
        }
        Ok(found)
    }

    fn resolve_symbol(&self, txn: &RoTxn<'_>, id: u64) -> Result<Arc<str>, LmdbError> {
        let shard = symbol_id_shard(id);
        if let Some(value) = self.symbols.by_id[shard]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .cloned()
        {
            return Ok(value);
        }
        let bytes = self
            .databases
            .symbols_by_id
            .get(txn, &id.to_be_bytes())?
            .ok_or(LmdbError::CorruptData("symbol identifier is missing"))?;
        let text: Arc<str> = Arc::from(
            str::from_utf8(bytes).map_err(|_| LmdbError::CorruptData("symbol is not UTF-8"))?,
        );
        self.cache_symbol(text.to_string(), id);
        Ok(text)
    }

    fn cached_id(&self, text: &str) -> Option<u64> {
        let shard = symbol_text_shard(text);
        self.symbols.by_text[shard]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(text)
            .copied()
    }

    fn cache_symbol(&self, text: String, id: u64) {
        let value: Arc<str> = Arc::from(text.as_str());
        let text_shard = symbol_text_shard(&text);
        let id_shard = symbol_id_shard(id);
        self.symbols.by_text[text_shard]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(text, id);
        self.symbols.by_id[id_shard]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, value);
    }

    fn cache_committed_symbols(&self, symbols: Vec<(String, u64)>) {
        for (text, id) in symbols {
            self.cache_symbol(text, id);
        }
    }
}

impl RelationshipReader for LmdbStore {
    fn latest_revision(&self) -> Result<Revision, EvaluationError> {
        let txn = self.env.read_txn().map_err(evaluation_error)?;
        let latest = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)
            .map_err(evaluation_error)?
            .ok_or_else(|| evaluation_error("latest revision is missing"))?;
        self.latest.fetch_max(latest, Ordering::AcqRel);
        Ok(Revision::from_u64(latest))
    }

    fn snapshot(
        &self,
        revision: Revision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError> {
        let txn = self.env.read_txn().map_err(evaluation_error)?;
        let cached_latest = self.latest.load(Ordering::Acquire);
        let latest = if revision.as_u64() <= cached_latest {
            cached_latest
        } else {
            let persisted = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)
                .map_err(evaluation_error)?
                .ok_or_else(|| evaluation_error("latest revision is missing"))?;
            self.latest.fetch_max(persisted, Ordering::AcqRel);
            persisted
        };
        if revision.as_u64() > latest {
            return Err(EvaluationError::revision_unavailable(format!(
                "relationship revision `{revision}` is unavailable"
            )));
        }
        Ok(Box::new(LmdbSnapshot {
            store: self,
            txn,
            revision,
        }))
    }
}

struct LmdbSnapshot<'a> {
    store: &'a LmdbStore,
    txn: RoTxn<'a, WithTls>,
    revision: Revision,
}

impl RelationshipSnapshot for LmdbSnapshot<'_> {
    fn revision(&self) -> Revision {
        self.revision
    }

    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        self.read_relation_inner(tenant, resource, relation)
            .map_err(evaluation_error)
    }

    fn list_resources(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
    ) -> Result<Vec<EntityRef>, EvaluationError> {
        self.list_resources_inner(tenant, resource_type)
            .map_err(evaluation_error)
    }

    fn list_resources_by_subject(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
        relations: &[Name],
        subject: &EntityRef,
    ) -> Result<Option<Vec<EntityRef>>, EvaluationError> {
        self.list_resources_by_subject_inner(tenant, resource_type, relations, subject)
            .map(Some)
            .map_err(evaluation_error)
    }
}

impl LmdbSnapshot<'_> {
    fn read_relation_inner(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
    ) -> Result<Vec<RelationshipTuple>, LmdbError> {
        let Some(tenant_id) = self.store.lookup_symbol(&self.txn, tenant.as_str())? else {
            return Ok(Vec::new());
        };
        let Some(kind_id) = self
            .store
            .lookup_symbol(&self.txn, resource.kind().as_str())?
        else {
            return Ok(Vec::new());
        };
        let Some(resource_id) = self.store.lookup_symbol(&self.txn, resource.id())? else {
            return Ok(Vec::new());
        };
        let Some(relation_id) = self.store.lookup_symbol(&self.txn, relation.as_str())? else {
            return Ok(Vec::new());
        };
        let prefix = encode_ids(&[tenant_id, kind_id, resource_id, relation_id]);
        let mut tuples = Vec::new();
        for entry in self
            .store
            .databases
            .forward
            .prefix_iter(&self.txn, &prefix)?
        {
            let (key, deleted) = entry?;
            let ids = decode_tuple_history(key)?;
            let deleted = decode_u64(deleted)?;
            if ids.created <= self.revision.as_u64() && self.revision.as_u64() < deleted {
                let subject_kind = self.store.resolve_symbol(&self.txn, ids.subject_kind)?;
                let subject_id = self.store.resolve_symbol(&self.txn, ids.subject_id)?;
                let subject = if ids.subject_relation == 0 {
                    EntityRef::new(subject_kind.as_ref(), subject_id.as_ref())?
                } else {
                    let subject_relation =
                        self.store.resolve_symbol(&self.txn, ids.subject_relation)?;
                    EntityRef::subject_set(
                        subject_kind.as_ref(),
                        subject_id.as_ref(),
                        subject_relation.as_ref(),
                    )?
                };
                tuples.push(RelationshipTuple::new(
                    tenant.clone(),
                    resource.clone(),
                    relation.as_str(),
                    subject,
                )?);
            }
        }
        Ok(tuples)
    }

    fn list_resources_inner(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
    ) -> Result<Vec<EntityRef>, LmdbError> {
        let Some(tenant_id) = self.store.lookup_symbol(&self.txn, tenant.as_str())? else {
            return Ok(Vec::new());
        };
        let Some(kind_id) = self
            .store
            .lookup_symbol(&self.txn, resource_type.as_str())?
        else {
            return Ok(Vec::new());
        };
        let prefix = encode_ids(&[tenant_id, kind_id]);
        let mut resources = Vec::new();
        for entry in self
            .store
            .databases
            .resource_history
            .prefix_iter(&self.txn, &prefix)?
        {
            let (key, deleted) = entry?;
            let ids = decode_resource_history(key)?;
            let deleted = decode_u64(deleted)?;
            if ids.created <= self.revision.as_u64() && self.revision.as_u64() < deleted {
                let resource_id = self.store.resolve_symbol(&self.txn, ids.resource_id)?;
                resources.push(EntityRef::new(
                    resource_type.as_str(),
                    resource_id.as_ref(),
                )?);
            }
        }
        Ok(resources)
    }

    fn list_resources_by_subject_inner(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
        relations: &[Name],
        subject: &EntityRef,
    ) -> Result<Vec<EntityRef>, LmdbError> {
        let Some(tenant_id) = self.store.lookup_symbol(&self.txn, tenant.as_str())? else {
            return Ok(Vec::new());
        };
        let Some(subject_kind) = self
            .store
            .lookup_symbol(&self.txn, subject.kind().as_str())?
        else {
            return Ok(Vec::new());
        };
        let Some(subject_id) = self.store.lookup_symbol(&self.txn, subject.id())? else {
            return Ok(Vec::new());
        };
        let subject_relation = match subject.relation() {
            Some(relation) => {
                let Some(id) = self.store.lookup_symbol(&self.txn, relation.as_str())? else {
                    return Ok(Vec::new());
                };
                id
            }
            None => 0,
        };
        let Some(resource_kind) = self
            .store
            .lookup_symbol(&self.txn, resource_type.as_str())?
        else {
            return Ok(Vec::new());
        };

        let mut resource_ids = std::collections::BTreeSet::new();
        for relation in relations {
            let Some(relation_id) = self.store.lookup_symbol(&self.txn, relation.as_str())? else {
                continue;
            };
            let prefix = encode_ids(&[
                tenant_id,
                subject_kind,
                subject_id,
                subject_relation,
                resource_kind,
                relation_id,
            ]);
            for entry in self
                .store
                .databases
                .reverse
                .prefix_iter(&self.txn, &prefix)?
            {
                let (key, deleted) = entry?;
                let decoded = decode_reverse_history(key)?;
                let deleted = decode_u64(deleted)?;
                if decoded.created <= self.revision.as_u64() && self.revision.as_u64() < deleted {
                    resource_ids.insert(decoded.resource_id);
                }
            }
        }

        resource_ids
            .into_iter()
            .map(|id| {
                let id = self.store.resolve_symbol(&self.txn, id)?;
                EntityRef::new(resource_type.as_str(), id.as_ref()).map_err(LmdbError::from)
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
struct TupleIds {
    tenant: u64,
    resource_kind: u64,
    resource_id: u64,
    relation: u64,
    subject_kind: u64,
    subject_id: u64,
    subject_relation: u64,
}

impl TupleIds {
    fn live_key(self) -> Vec<u8> {
        encode_ids(&[
            self.tenant,
            self.resource_kind,
            self.resource_id,
            self.relation,
            self.subject_kind,
            self.subject_id,
            self.subject_relation,
        ])
    }

    fn history_key(self, created: u64) -> Vec<u8> {
        encode_ids(&[
            self.tenant,
            self.resource_kind,
            self.resource_id,
            self.relation,
            self.subject_kind,
            self.subject_id,
            self.subject_relation,
            created,
        ])
    }

    fn reverse_key(self, created: u64) -> Vec<u8> {
        encode_ids(&[
            self.tenant,
            self.subject_kind,
            self.subject_id,
            self.subject_relation,
            self.resource_kind,
            self.relation,
            self.resource_id,
            created,
        ])
    }

    fn resource_key(self) -> Vec<u8> {
        encode_ids(&[self.tenant, self.resource_kind, self.resource_id])
    }

    fn resource_history_key(self, created: u64) -> Vec<u8> {
        encode_ids(&[self.tenant, self.resource_kind, self.resource_id, created])
    }
}

struct DecodedTupleHistory {
    subject_kind: u64,
    subject_id: u64,
    subject_relation: u64,
    created: u64,
}

struct DecodedResourceHistory {
    resource_id: u64,
    created: u64,
}

struct DecodedReverseHistory {
    resource_id: u64,
    created: u64,
}

fn encode_ids(ids: &[u64]) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(ids.len() * 8);
    for id in ids {
        encoded.extend_from_slice(&id.to_be_bytes());
    }
    encoded
}

fn decode_tuple_history(key: &[u8]) -> Result<DecodedTupleHistory, LmdbError> {
    if key.len() != 64 {
        return Err(LmdbError::CorruptData("forward key has the wrong length"));
    }
    Ok(DecodedTupleHistory {
        subject_kind: decode_u64(&key[32..40])?,
        subject_id: decode_u64(&key[40..48])?,
        subject_relation: decode_u64(&key[48..56])?,
        created: decode_u64(&key[56..64])?,
    })
}

fn decode_resource_history(key: &[u8]) -> Result<DecodedResourceHistory, LmdbError> {
    if key.len() != 32 {
        return Err(LmdbError::CorruptData(
            "resource history key has the wrong length",
        ));
    }
    Ok(DecodedResourceHistory {
        resource_id: decode_u64(&key[16..24])?,
        created: decode_u64(&key[24..32])?,
    })
}

fn decode_reverse_history(key: &[u8]) -> Result<DecodedReverseHistory, LmdbError> {
    if key.len() != 64 {
        return Err(LmdbError::CorruptData(
            "reverse history key has the wrong length",
        ));
    }
    Ok(DecodedReverseHistory {
        resource_id: decode_u64(&key[48..56])?,
        created: decode_u64(&key[56..64])?,
    })
}

fn read_u64<K: AsRef<[u8]>>(
    database: &RawDatabase,
    txn: &RoTxn<'_>,
    key: K,
) -> Result<Option<u64>, LmdbError> {
    database.get(txn, key.as_ref())?.map(decode_u64).transpose()
}

fn put_u64(
    database: &RawDatabase,
    txn: &mut RwTxn<'_>,
    key: &[u8],
    value: u64,
) -> Result<(), LmdbError> {
    database.put(txn, key, &value.to_be_bytes())?;
    Ok(())
}

fn decode_u64(bytes: &[u8]) -> Result<u64, LmdbError> {
    let array: [u8; 8] = bytes
        .try_into()
        .map_err(|_| LmdbError::CorruptData("integer has the wrong length"))?;
    Ok(u64::from_be_bytes(array))
}

fn put_pair(
    database: &RawDatabase,
    txn: &mut RwTxn<'_>,
    key: &[u8],
    first: u64,
    second: u64,
) -> Result<(), LmdbError> {
    let mut value = [0_u8; 16];
    value[..8].copy_from_slice(&first.to_be_bytes());
    value[8..].copy_from_slice(&second.to_be_bytes());
    database.put(txn, key, &value)?;
    Ok(())
}

fn decode_pair(bytes: &[u8]) -> Result<(u64, u64), LmdbError> {
    if bytes.len() != 16 {
        return Err(LmdbError::CorruptData("integer pair has the wrong length"));
    }
    Ok((decode_u64(&bytes[..8])?, decode_u64(&bytes[8..])?))
}

fn append_symbol(bucket: &mut Vec<u8>, id: u64, text: &str) -> Result<(), LmdbError> {
    let length =
        u32::try_from(text.len()).map_err(|_| LmdbError::CorruptData("symbol is too large"))?;
    bucket.extend_from_slice(&id.to_be_bytes());
    bucket.extend_from_slice(&length.to_be_bytes());
    bucket.extend_from_slice(text.as_bytes());
    Ok(())
}

fn find_symbol(bucket: &[u8], target: &str) -> Result<Option<u64>, LmdbError> {
    let mut offset = 0;
    while offset < bucket.len() {
        if bucket.len() - offset < 12 {
            return Err(LmdbError::CorruptData("symbol bucket header is truncated"));
        }
        let id = decode_u64(&bucket[offset..offset + 8])?;
        let length = u32::from_be_bytes(
            bucket[offset + 8..offset + 12]
                .try_into()
                .map_err(|_| LmdbError::CorruptData("symbol length is malformed"))?,
        ) as usize;
        offset += 12;
        let end = offset
            .checked_add(length)
            .ok_or(LmdbError::CorruptData("symbol length overflowed"))?;
        let text = bucket
            .get(offset..end)
            .ok_or(LmdbError::CorruptData("symbol bucket is truncated"))?;
        if text == target.as_bytes() {
            return Ok(Some(id));
        }
        offset = end;
    }
    Ok(None)
}

fn evaluation_error(error: impl Display) -> EvaluationError {
    EvaluationError::store_unavailable(format!("LMDB relationship store failed: {error}"))
}

fn symbol_text_shard(text: &str) -> usize {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish() as usize & (CACHE_SHARDS - 1)
}

const fn symbol_id_shard(id: u64) -> usize {
    id as usize & (CACHE_SHARDS - 1)
}
