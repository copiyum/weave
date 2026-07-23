//! Durable, exact-revision relationship storage backed by LMDB.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::str;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use heed::types::Bytes;
use heed::{CompactionOption, Database, Env, EnvOpenOptions, RoTxn, RwTxn, WithTls};
use weave_core::{
    AuthIr, AuthorizationRevision, EntityRef, EvaluationError, InputError, ModelId, Mutation, Name,
    RelationshipFilter, RelationshipReader, RelationshipSnapshot, RelationshipTuple, Revision,
    TenantId,
};

const SCHEMA_VERSION: u64 = 2;
const LIVE: u64 = u64::MAX;
const DEFAULT_MAX_READERS: u32 = 512;
const DEFAULT_MAP_SIZE_64_BIT: usize = 1 << 40;
const DEFAULT_MAP_SIZE_32_BIT: usize = 1 << 30;
const DEFAULT_MAX_HISTORY_REVISIONS: u64 = 10_000;
const MAX_PRUNE_SLACK: u64 = 1_024;
const CACHE_SHARDS: usize = 64;

const LATEST_REVISION: &[u8] = b"latest_revision";
const OLDEST_REVISION: &[u8] = b"oldest_revision";
const NEXT_SYMBOL: &[u8] = b"next_symbol";
const SYMBOL_GENERATION: &[u8] = b"symbol_generation";
const VERSION: &[u8] = b"schema_version";

type RawDatabase = Database<Bytes, Bytes>;

/// LMDB environment sizing and concurrency options.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LmdbOptions {
    map_size: usize,
    max_readers: u32,
    max_history_revisions: u64,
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
            max_history_revisions: DEFAULT_MAX_HISTORY_REVISIONS,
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

    /// Sets the number of exact relationship revisions retained on disk.
    #[must_use]
    pub const fn max_history_revisions(mut self, revisions: u64) -> Self {
        self.max_history_revisions = revisions;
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

    /// Returns the configured exact-revision retention window.
    #[must_use]
    pub const fn configured_max_history_revisions(self) -> u64 {
        self.max_history_revisions
    }
}

impl Default for LmdbOptions {
    fn default() -> Self {
        Self::new()
    }
}

/// Constant-time operational metrics for one LMDB environment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LmdbStats {
    /// Newest complete authorization revision.
    pub latest_revision: AuthorizationRevision,
    /// Oldest relationship revision still available for exact reads.
    pub oldest_relationship_revision: Revision,
    /// Number of relationship revisions in the retained window.
    pub retained_revisions: u64,
    /// Number of currently live tuples.
    pub live_tuples: u64,
    /// Configured sparse LMDB map size.
    pub map_size: usize,
    /// Bytes occupied by non-free LMDB pages.
    pub used_bytes: u64,
    /// Current size of the LMDB data file.
    pub file_bytes: u64,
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
    /// A writer used a model other than the store's active model.
    ModelMismatch,
    /// The store advanced beyond a caller's optimistic precondition.
    RevisionConflict {
        /// Revision required by the caller.
        expected: AuthorizationRevision,
        /// Revision active when the write transaction began.
        actual: AuthorizationRevision,
    },
    /// An atomic write exceeds the backend safety bound.
    BatchTooLarge,
    /// The storage directory could not be created.
    Io(std::io::Error),
    /// Restore requires a new or empty destination directory.
    RestoreTargetNotEmpty,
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
            Self::ModelMismatch => {
                formatter.write_str("authorization model does not match the store's active model")
            }
            Self::RevisionConflict { expected, actual } => write!(
                formatter,
                "authorization revision conflict: expected `{expected}`, actual `{actual}`"
            ),
            Self::BatchTooLarge => write!(
                formatter,
                "mutation batch exceeds limit {}",
                weave_core::MAX_WRITE_BATCH
            ),
            Self::Io(error) => write!(formatter, "LMDB directory error: {error}"),
            Self::RestoreTargetNotEmpty => formatter.write_str("LMDB restore target must be empty"),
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
            | Self::InvalidOption(_)
            | Self::ModelMismatch
            | Self::RevisionConflict { .. }
            | Self::BatchTooLarge
            | Self::RestoreTargetNotEmpty => None,
        }
    }
}

impl LmdbError {
    /// Returns whether LMDB rejected the write because the configured map is full.
    #[must_use]
    pub fn is_capacity_exhausted(&self) -> bool {
        matches!(
            self,
            Self::Database(heed::Error::Mdb(heed::MdbError::MapFull))
        )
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
    symbols_by_hash: RawDatabase,
    symbols_by_id: RawDatabase,
    model_activations: RawDatabase,
    metadata: RawDatabase,
}

struct SymbolCache {
    by_text: [RwLock<TextSymbolCache>; CACHE_SHARDS],
    by_id: [RwLock<IdSymbolCache>; CACHE_SHARDS],
}

type TextSymbolCache = HashMap<String, (u64, u64)>;
type IdSymbolCache = HashMap<(u64, u64), Arc<str>>;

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
    symbol_generation: AtomicU64,
    max_history_revisions: u64,
    symbols: Box<SymbolCache>,
}

impl LmdbStore {
    /// Opens or creates a store using high-throughput safe defaults.
    pub fn open(path: impl AsRef<Path>, model: &AuthIr) -> Result<Self, LmdbError> {
        Self::open_with_options(path, model, LmdbOptions::default())
    }

    /// Opens or creates a store with explicit map and reader sizing.
    pub fn open_with_options(
        path: impl AsRef<Path>,
        model: &AuthIr,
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
        if options.max_history_revisions == 0 {
            return Err(LmdbError::InvalidOption(
                "LMDB history retention must be greater than zero",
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
        let databases = Self::open_databases(&env, model.id())?;
        let read_txn = env.read_txn()?;
        let latest = read_u64(&databases.metadata, &read_txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        let symbol_generation = read_u64(&databases.metadata, &read_txn, SYMBOL_GENERATION)?
            .ok_or(LmdbError::CorruptData("symbol generation is missing"))?;
        drop(read_txn);

        let store = Self {
            path,
            env,
            databases,
            latest: AtomicU64::new(latest),
            symbol_generation: AtomicU64::new(symbol_generation),
            max_history_revisions: options.max_history_revisions,
            symbols: Box::new(SymbolCache::default()),
        };
        store.activate_model(model)?;
        Ok(store)
    }

    fn open_databases(env: &Env, model: ModelId) -> Result<Databases, LmdbError> {
        let mut txn = env.write_txn()?;
        let databases = Databases {
            forward: env.create_database(&mut txn, Some("forward"))?,
            reverse: env.create_database(&mut txn, Some("reverse"))?,
            live_tuples: env.create_database(&mut txn, Some("live_tuples"))?,
            symbols_by_hash: env.create_database(&mut txn, Some("symbols_by_hash"))?,
            symbols_by_id: env.create_database(&mut txn, Some("symbols_by_id"))?,
            model_activations: env.create_database(&mut txn, Some("model_activations"))?,
            metadata: env.create_database(&mut txn, Some("metadata"))?,
        };

        match read_u64(&databases.metadata, &txn, VERSION)? {
            Some(SCHEMA_VERSION) => {}
            Some(1) => {
                put_model_activation(&databases.model_activations, &mut txn, 0, model)?;
                put_u64(&databases.metadata, &mut txn, VERSION, SCHEMA_VERSION)?;
                put_u64(&databases.metadata, &mut txn, OLDEST_REVISION, 0)?;
                put_u64(&databases.metadata, &mut txn, SYMBOL_GENERATION, 0)?;
            }
            Some(version) => return Err(LmdbError::IncompatibleSchema(version)),
            None => {
                put_u64(&databases.metadata, &mut txn, VERSION, SCHEMA_VERSION)?;
                put_u64(&databases.metadata, &mut txn, LATEST_REVISION, 0)?;
                put_u64(&databases.metadata, &mut txn, OLDEST_REVISION, 0)?;
                put_u64(&databases.metadata, &mut txn, NEXT_SYMBOL, 1)?;
                put_u64(&databases.metadata, &mut txn, SYMBOL_GENERATION, 0)?;
                put_model_activation(&databases.model_activations, &mut txn, 0, model)?;
            }
        }
        if read_u64(&databases.metadata, &txn, OLDEST_REVISION)?.is_none() {
            put_u64(&databases.metadata, &mut txn, OLDEST_REVISION, 0)?;
        }
        if read_u64(&databases.metadata, &txn, SYMBOL_GENERATION)?.is_none() {
            put_u64(&databases.metadata, &mut txn, SYMBOL_GENERATION, 0)?;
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

    /// Writes a transactionally consistent compact LMDB backup file.
    pub fn backup(&self, path: impl AsRef<Path>) -> Result<(), LmdbError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = self.env.copy_to_path(path, CompactionOption::Enabled)?;
        file.sync_all()?;
        Ok(())
    }

    /// Restores a backup into a new empty directory and verifies it by opening it.
    pub fn restore(
        backup: impl AsRef<Path>,
        target: impl AsRef<Path>,
        model: &AuthIr,
        options: LmdbOptions,
    ) -> Result<Self, LmdbError> {
        let target = target.as_ref();
        if target.exists() && std::fs::read_dir(target)?.next().is_some() {
            return Err(LmdbError::RestoreTargetNotEmpty);
        }
        std::fs::create_dir_all(target)?;
        std::fs::copy(backup, target.join("data.mdb"))?;
        Self::open_with_options(target, model, options)
    }

    /// Returns bounded operational storage metrics without scanning tuple data.
    pub fn stats(&self) -> Result<LmdbStats, LmdbError> {
        let txn = self.env.read_txn()?;
        let latest = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        let oldest = read_u64(&self.databases.metadata, &txn, OLDEST_REVISION)?
            .ok_or(LmdbError::CorruptData("oldest revision is missing"))?;
        let model = model_at(&self.databases.model_activations, &txn, latest)?;
        let live_tuples = self.databases.live_tuples.len(&txn)?;
        drop(txn);
        let file_bytes = std::fs::metadata(self.path.join("data.mdb"))?.len();
        Ok(LmdbStats {
            latest_revision: AuthorizationRevision::new(model, Revision::from_u64(latest)),
            oldest_relationship_revision: Revision::from_u64(oldest),
            retained_revisions: latest.saturating_sub(oldest).saturating_add(1),
            live_tuples,
            map_size: self.env.info().map_size,
            used_bytes: self.env.non_free_pages_size()?,
            file_bytes,
        })
    }

    /// Immediately prunes history outside the configured retention window.
    pub fn prune_history(&self) -> Result<Revision, LmdbError> {
        let mut txn = self.env.write_txn()?;
        let latest = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        let retain_from = latest.saturating_sub(self.max_history_revisions - 1);
        let generation = self.prune_before(&mut txn, retain_from)?;
        txn.commit()?;
        self.clear_symbol_cache();
        self.symbol_generation.store(generation, Ordering::Release);
        Ok(Revision::from_u64(retain_from))
    }

    /// Validates and commits an entire mutation batch atomically.
    pub fn write(
        &self,
        model: &AuthIr,
        mutations: &[Mutation],
    ) -> Result<AuthorizationRevision, LmdbError> {
        self.write_if(model, None, mutations)
    }

    /// Commits a batch only if the exact authorization revision still matches.
    pub fn write_if(
        &self,
        model: &AuthIr,
        expected: Option<AuthorizationRevision>,
        mutations: &[Mutation],
    ) -> Result<AuthorizationRevision, LmdbError> {
        if mutations.len() > weave_core::MAX_WRITE_BATCH {
            return Err(LmdbError::BatchTooLarge);
        }
        for mutation in mutations {
            model.validate_tuple(mutation.tuple())?;
        }

        let mut txn = self.env.write_txn()?;
        let symbol_generation = self.refresh_symbol_cache(&txn)?;
        let persisted = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        let active_model = model_at(&self.databases.model_activations, &txn, persisted)?;
        if active_model != model.id() {
            return Err(LmdbError::ModelMismatch);
        }
        let actual = AuthorizationRevision::new(active_model, Revision::from_u64(persisted));
        if let Some(expected) = expected
            && expected != actual
        {
            return Err(LmdbError::RevisionConflict { expected, actual });
        }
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
                        symbol_generation,
                    )?;
                    changed |= self.touch(&mut txn, ids, next)?;
                }
                Mutation::Delete(_) => {
                    if let Some(ids) = self.lookup_tuple(&txn, tuple, symbol_generation)? {
                        changed |= self.delete(&mut txn, ids, next)?;
                    }
                }
            }
        }

        if !changed {
            return Ok(AuthorizationRevision::new(
                model.id(),
                Revision::from_u64(persisted),
            ));
        }

        put_u64(&self.databases.metadata, &mut txn, LATEST_REVISION, next)?;
        put_u64(&self.databases.metadata, &mut txn, NEXT_SYMBOL, next_symbol)?;
        let pruned = self.prune_if_needed(&mut txn, next)?;
        txn.commit()?;
        self.latest.store(next, Ordering::Release);
        if let Some(generation) = pruned {
            self.clear_symbol_cache();
            self.symbol_generation.store(generation, Ordering::Release);
        } else {
            self.cache_committed_symbols(committed_symbols, symbol_generation);
        }
        Ok(AuthorizationRevision::new(
            model.id(),
            Revision::from_u64(next),
        ))
    }

    /// Validates all live tuples and atomically activates a new model revision.
    pub fn activate_model(&self, model: &AuthIr) -> Result<AuthorizationRevision, LmdbError> {
        let mut txn = self.env.write_txn()?;
        let symbol_generation = self.refresh_symbol_cache(&txn)?;
        let latest = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        if model_at(&self.databases.model_activations, &txn, latest)? == model.id() {
            return Ok(AuthorizationRevision::new(
                model.id(),
                Revision::from_u64(latest),
            ));
        }

        for entry in self.databases.live_tuples.iter(&txn)? {
            let (key, _) = entry?;
            model.validate_tuple(&self.tuple_from_live_key(&txn, key, symbol_generation)?)?;
        }
        let next = latest.checked_add(1).ok_or(LmdbError::RevisionExhausted)?;
        put_model_activation(
            &self.databases.model_activations,
            &mut txn,
            next,
            model.id(),
        )?;
        put_u64(&self.databases.metadata, &mut txn, LATEST_REVISION, next)?;
        let pruned = self.prune_if_needed(&mut txn, next)?;
        txn.commit()?;
        self.latest.store(next, Ordering::Release);
        if let Some(generation) = pruned {
            self.clear_symbol_cache();
            self.symbol_generation.store(generation, Ordering::Release);
        }
        Ok(AuthorizationRevision::new(
            model.id(),
            Revision::from_u64(next),
        ))
    }

    fn tuple_from_live_key(
        &self,
        txn: &RoTxn<'_>,
        key: &[u8],
        generation: u64,
    ) -> Result<RelationshipTuple, LmdbError> {
        self.tuple_from_ids(txn, decode_live_tuple(key)?, generation)
    }

    fn tuple_from_ids(
        &self,
        txn: &RoTxn<'_>,
        ids: TupleIds,
        generation: u64,
    ) -> Result<RelationshipTuple, LmdbError> {
        let tenant = self.resolve_symbol(txn, ids.tenant, generation)?;
        let resource_kind = self.resolve_symbol(txn, ids.resource_kind, generation)?;
        let resource_id = self.resolve_symbol(txn, ids.resource_id, generation)?;
        let relation = self.resolve_symbol(txn, ids.relation, generation)?;
        let subject_kind = self.resolve_symbol(txn, ids.subject_kind, generation)?;
        let subject_id = self.resolve_symbol(txn, ids.subject_id, generation)?;
        let subject = if ids.subject_relation == 0 {
            EntityRef::new(subject_kind.as_ref(), subject_id.as_ref())?
        } else {
            let subject_relation = self.resolve_symbol(txn, ids.subject_relation, generation)?;
            EntityRef::subject_set(
                subject_kind.as_ref(),
                subject_id.as_ref(),
                subject_relation.as_ref(),
            )?
        };
        Ok(RelationshipTuple::new(
            TenantId::new(tenant.as_ref())?,
            EntityRef::new(resource_kind.as_ref(), resource_id.as_ref())?,
            relation.as_ref(),
            subject,
        )?)
    }

    fn prune_if_needed(&self, txn: &mut RwTxn<'_>, latest: u64) -> Result<Option<u64>, LmdbError> {
        let oldest = read_u64(&self.databases.metadata, txn, OLDEST_REVISION)?
            .ok_or(LmdbError::CorruptData("oldest revision is missing"))?;
        let slack = (self.max_history_revisions / 10).clamp(1, MAX_PRUNE_SLACK);
        if latest.saturating_sub(oldest) >= self.max_history_revisions.saturating_add(slack) {
            return self
                .prune_before(txn, latest.saturating_sub(self.max_history_revisions - 1))
                .map(Some);
        }
        Ok(None)
    }

    fn prune_before(&self, txn: &mut RwTxn<'_>, retain_from: u64) -> Result<u64, LmdbError> {
        let oldest = read_u64(&self.databases.metadata, txn, OLDEST_REVISION)?
            .ok_or(LmdbError::CorruptData("oldest revision is missing"))?;
        if retain_from <= oldest {
            return read_u64(&self.databases.metadata, txn, SYMBOL_GENERATION)?
                .ok_or(LmdbError::CorruptData("symbol generation is missing"));
        }
        delete_expired(&self.databases.forward, txn, retain_from)?;
        delete_expired(&self.databases.reverse, txn, retain_from)?;
        self.gc_symbols(txn)?;

        let active_model = model_at(&self.databases.model_activations, txn, retain_from)?;
        let obsolete = self
            .databases
            .model_activations
            .iter(txn)?
            .map(|entry| entry.map(|(key, _)| key.to_vec()))
            .collect::<Result<Vec<_>, _>>()?;
        for key in obsolete
            .into_iter()
            .filter(|key| decode_u64(key).is_ok_and(|revision| revision < retain_from))
        {
            self.databases.model_activations.delete(txn, &key)?;
        }
        put_model_activation(
            &self.databases.model_activations,
            txn,
            retain_from,
            active_model,
        )?;
        put_u64(&self.databases.metadata, txn, OLDEST_REVISION, retain_from)?;
        let generation = read_u64(&self.databases.metadata, txn, SYMBOL_GENERATION)?
            .ok_or(LmdbError::CorruptData("symbol generation is missing"))?
            .checked_add(1)
            .ok_or(LmdbError::CorruptData("symbol generation overflowed"))?;
        put_u64(&self.databases.metadata, txn, SYMBOL_GENERATION, generation)?;
        Ok(generation)
    }

    fn gc_symbols(&self, txn: &mut RwTxn<'_>) -> Result<(), LmdbError> {
        let mut referenced = HashSet::new();
        for entry in self.databases.forward.iter(txn)? {
            let (key, _) = entry?;
            let (ids, _) = decode_tuple_ids_history(key)?;
            referenced.extend([
                ids.tenant,
                ids.resource_kind,
                ids.resource_id,
                ids.relation,
                ids.subject_kind,
                ids.subject_id,
            ]);
            if ids.subject_relation != 0 {
                referenced.insert(ids.subject_relation);
            }
        }

        let unused = self
            .databases
            .symbols_by_id
            .iter(txn)?
            .filter_map(|entry| match entry {
                Ok((key, text)) => match decode_u64(key) {
                    Ok(id) if !referenced.contains(&id) => {
                        Some(Ok((id, text.to_vec(), key.to_vec())))
                    }
                    Ok(_) => None,
                    Err(error) => Some(Err(error)),
                },
                Err(error) => Some(Err(LmdbError::Database(error))),
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (id, text, id_key) in unused {
            self.databases.symbols_by_id.delete(txn, &id_key)?;
            let hash = blake3::hash(&text);
            let bucket = self
                .databases
                .symbols_by_hash
                .get(txn, hash.as_bytes())?
                .ok_or(LmdbError::CorruptData("symbol hash bucket is missing"))?;
            let retained = remove_symbol(bucket, id)?;
            if retained.is_empty() {
                self.databases
                    .symbols_by_hash
                    .delete(txn, hash.as_bytes())?;
            } else {
                self.databases
                    .symbols_by_hash
                    .put(txn, hash.as_bytes(), &retained)?;
            }
        }
        Ok(())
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
        Ok(true)
    }

    fn intern_tuple(
        &self,
        txn: &mut RwTxn<'_>,
        tuple: &RelationshipTuple,
        next_symbol: &mut u64,
        committed: &mut Vec<(String, u64)>,
        generation: u64,
    ) -> Result<TupleIds, LmdbError> {
        Ok(TupleIds {
            tenant: self.intern_symbol(
                txn,
                tuple.tenant().as_str(),
                next_symbol,
                committed,
                generation,
            )?,
            resource_kind: self.intern_symbol(
                txn,
                tuple.resource().kind().as_str(),
                next_symbol,
                committed,
                generation,
            )?,
            resource_id: self.intern_symbol(
                txn,
                tuple.resource().id(),
                next_symbol,
                committed,
                generation,
            )?,
            relation: self.intern_symbol(
                txn,
                tuple.relation().as_str(),
                next_symbol,
                committed,
                generation,
            )?,
            subject_kind: self.intern_symbol(
                txn,
                tuple.subject().kind().as_str(),
                next_symbol,
                committed,
                generation,
            )?,
            subject_id: self.intern_symbol(
                txn,
                tuple.subject().id(),
                next_symbol,
                committed,
                generation,
            )?,
            subject_relation: match tuple.subject().relation() {
                Some(relation) => {
                    self.intern_symbol(txn, relation.as_str(), next_symbol, committed, generation)?
                }
                None => 0,
            },
        })
    }

    fn lookup_tuple(
        &self,
        txn: &RwTxn<'_>,
        tuple: &RelationshipTuple,
        generation: u64,
    ) -> Result<Option<TupleIds>, LmdbError> {
        let Some(tenant) = self.lookup_symbol(txn, tuple.tenant().as_str(), generation)? else {
            return Ok(None);
        };
        let Some(resource_kind) =
            self.lookup_symbol(txn, tuple.resource().kind().as_str(), generation)?
        else {
            return Ok(None);
        };
        let Some(resource_id) = self.lookup_symbol(txn, tuple.resource().id(), generation)? else {
            return Ok(None);
        };
        let Some(relation) = self.lookup_symbol(txn, tuple.relation().as_str(), generation)? else {
            return Ok(None);
        };
        let Some(subject_kind) =
            self.lookup_symbol(txn, tuple.subject().kind().as_str(), generation)?
        else {
            return Ok(None);
        };
        let Some(subject_id) = self.lookup_symbol(txn, tuple.subject().id(), generation)? else {
            return Ok(None);
        };
        let subject_relation = match tuple.subject().relation() {
            Some(value) => {
                let Some(id) = self.lookup_symbol(txn, value.as_str(), generation)? else {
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
        generation: u64,
    ) -> Result<u64, LmdbError> {
        if let Some(id) = self.cached_id(text, generation) {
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

    fn lookup_symbol(
        &self,
        txn: &RoTxn<'_>,
        text: &str,
        generation: u64,
    ) -> Result<Option<u64>, LmdbError> {
        if let Some(id) = self.cached_id(text, generation) {
            return Ok(Some(id));
        }
        let hash = blake3::hash(text.as_bytes());
        let Some(bucket) = self.databases.symbols_by_hash.get(txn, hash.as_bytes())? else {
            return Ok(None);
        };
        let found = find_symbol(bucket, text)?;
        if let Some(id) = found {
            self.cache_symbol(text.to_owned(), id, generation);
        }
        Ok(found)
    }

    fn resolve_symbol(
        &self,
        txn: &RoTxn<'_>,
        id: u64,
        generation: u64,
    ) -> Result<Arc<str>, LmdbError> {
        let shard = symbol_id_shard(id);
        if let Some(value) = self.symbols.by_id[shard]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(generation, id))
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
        self.cache_symbol(text.to_string(), id, generation);
        Ok(text)
    }

    fn cached_id(&self, text: &str, generation: u64) -> Option<u64> {
        let shard = symbol_text_shard(text);
        self.symbols.by_text[shard]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(text)
            .filter(|(cached_generation, _)| *cached_generation == generation)
            .map(|(_, id)| *id)
    }

    fn cache_symbol(&self, text: String, id: u64, generation: u64) {
        let value: Arc<str> = Arc::from(text.as_str());
        let text_shard = symbol_text_shard(&text);
        let id_shard = symbol_id_shard(id);
        self.symbols.by_text[text_shard]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(text, (generation, id));
        self.symbols.by_id[id_shard]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((generation, id), value);
    }

    fn cache_committed_symbols(&self, symbols: Vec<(String, u64)>, generation: u64) {
        for (text, id) in symbols {
            self.cache_symbol(text, id, generation);
        }
    }

    fn refresh_symbol_cache(&self, txn: &RoTxn<'_>) -> Result<u64, LmdbError> {
        let generation = read_u64(&self.databases.metadata, txn, SYMBOL_GENERATION)?
            .ok_or(LmdbError::CorruptData("symbol generation is missing"))?;
        let observed = self.symbol_generation.load(Ordering::Acquire);
        if generation > observed {
            self.clear_symbol_cache();
            self.symbol_generation
                .fetch_max(generation, Ordering::AcqRel);
        }
        Ok(generation)
    }

    fn clear_symbol_cache(&self) {
        for shard in &self.symbols.by_text {
            shard
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
        for shard in &self.symbols.by_id {
            shard
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
    }
}

impl RelationshipReader for LmdbStore {
    fn latest_revision(&self) -> Result<AuthorizationRevision, EvaluationError> {
        let txn = self.env.read_txn().map_err(evaluation_error)?;
        let latest = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)
            .map_err(evaluation_error)?
            .ok_or_else(|| evaluation_error("latest revision is missing"))?;
        self.latest.fetch_max(latest, Ordering::AcqRel);
        let model =
            model_at(&self.databases.model_activations, &txn, latest).map_err(evaluation_error)?;
        Ok(AuthorizationRevision::new(
            model,
            Revision::from_u64(latest),
        ))
    }

    fn snapshot(
        &self,
        revision: AuthorizationRevision,
    ) -> Result<Box<dyn RelationshipSnapshot + '_>, EvaluationError> {
        let txn = self.env.read_txn().map_err(evaluation_error)?;
        let symbol_generation = self.refresh_symbol_cache(&txn).map_err(evaluation_error)?;
        let oldest = read_u64(&self.databases.metadata, &txn, OLDEST_REVISION)
            .map_err(evaluation_error)?
            .ok_or_else(|| evaluation_error("oldest revision is missing"))?;
        let relationship_revision = revision.relationships().as_u64();
        if relationship_revision < oldest {
            return Err(EvaluationError::revision_unavailable(format!(
                "authorization revision `{revision}` is outside the retained window"
            )));
        }
        let cached_latest = self.latest.load(Ordering::Acquire);
        let latest = if relationship_revision <= cached_latest {
            cached_latest
        } else {
            let persisted = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)
                .map_err(evaluation_error)?
                .ok_or_else(|| evaluation_error("latest revision is missing"))?;
            self.latest.fetch_max(persisted, Ordering::AcqRel);
            persisted
        };
        if relationship_revision > latest {
            return Err(EvaluationError::revision_unavailable(format!(
                "relationship revision `{revision}` is unavailable"
            )));
        }
        let persisted_model = model_at(
            &self.databases.model_activations,
            &txn,
            relationship_revision,
        )
        .map_err(evaluation_error)?;
        if revision.model() != persisted_model {
            return Err(EvaluationError::model_mismatch(
                "authorization revision model does not match its relationship snapshot",
            ));
        }
        Ok(Box::new(LmdbSnapshot {
            store: self,
            txn,
            revision,
            symbol_generation,
        }))
    }
}

struct LmdbSnapshot<'a> {
    store: &'a LmdbStore,
    txn: RoTxn<'a, WithTls>,
    revision: AuthorizationRevision,
    symbol_generation: u64,
}

impl RelationshipSnapshot for LmdbSnapshot<'_> {
    fn revision(&self) -> AuthorizationRevision {
        self.revision
    }

    fn read_relation(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        self.read_relation_inner(tenant, resource, relation, limit)
            .map_err(evaluation_error)
    }

    fn list_resources_by_subject(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
        relations: &[Name],
        subject: &EntityRef,
        limit: usize,
    ) -> Result<Option<Vec<EntityRef>>, EvaluationError> {
        self.list_resources_by_subject_inner(tenant, resource_type, relations, subject, limit)
            .map(Some)
            .map_err(evaluation_error)
    }

    fn read_relationships(
        &self,
        filter: &RelationshipFilter,
        after: Option<&RelationshipTuple>,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, EvaluationError> {
        self.read_relationships_inner(filter, after, limit)
            .map_err(evaluation_error)
    }
}

impl LmdbSnapshot<'_> {
    fn read_relationships_inner(
        &self,
        filter: &RelationshipFilter,
        after: Option<&RelationshipTuple>,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, LmdbError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Some(tenant) = self.store.lookup_symbol(
            &self.txn,
            filter.tenant().as_str(),
            self.symbol_generation,
        )?
        else {
            return Ok(Vec::new());
        };
        let mut prefix_ids = vec![tenant];
        if let Some(resource) = filter.resource() {
            if resource.relation().is_some() {
                return Ok(Vec::new());
            }
            let Some(kind) = self.store.lookup_symbol(
                &self.txn,
                resource.kind().as_str(),
                self.symbol_generation,
            )?
            else {
                return Ok(Vec::new());
            };
            let Some(id) =
                self.store
                    .lookup_symbol(&self.txn, resource.id(), self.symbol_generation)?
            else {
                return Ok(Vec::new());
            };
            prefix_ids.extend([kind, id]);
            if let Some(relation) = filter.relation() {
                let Some(relation) = self.store.lookup_symbol(
                    &self.txn,
                    relation.as_str(),
                    self.symbol_generation,
                )?
                else {
                    return Ok(Vec::new());
                };
                prefix_ids.push(relation);
            }
        }
        let prefix = encode_ids(&prefix_ids);
        let revision = self.revision.relationships().as_u64();
        let mut tuples = std::collections::BTreeSet::new();
        for entry in self
            .store
            .databases
            .forward
            .prefix_iter(&self.txn, &prefix)?
        {
            let (key, deleted) = entry?;
            let (ids, created) = decode_tuple_ids_history(key)?;
            if created <= revision && revision < decode_u64(deleted)? {
                let tuple = self
                    .store
                    .tuple_from_ids(&self.txn, ids, self.symbol_generation)?;
                if filter.matches(&tuple) && after.is_none_or(|after| tuple > *after) {
                    tuples.insert(tuple);
                    if tuples.len() > limit {
                        tuples.pop_last();
                    }
                }
            }
        }
        Ok(tuples.into_iter().collect())
    }

    fn read_relation_inner(
        &self,
        tenant: &TenantId,
        resource: &EntityRef,
        relation: &Name,
        limit: usize,
    ) -> Result<Vec<RelationshipTuple>, LmdbError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Some(tenant_id) =
            self.store
                .lookup_symbol(&self.txn, tenant.as_str(), self.symbol_generation)?
        else {
            return Ok(Vec::new());
        };
        let Some(kind_id) = self.store.lookup_symbol(
            &self.txn,
            resource.kind().as_str(),
            self.symbol_generation,
        )?
        else {
            return Ok(Vec::new());
        };
        let Some(resource_id) =
            self.store
                .lookup_symbol(&self.txn, resource.id(), self.symbol_generation)?
        else {
            return Ok(Vec::new());
        };
        let Some(relation_id) =
            self.store
                .lookup_symbol(&self.txn, relation.as_str(), self.symbol_generation)?
        else {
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
            if ids.created <= self.revision.relationships().as_u64()
                && self.revision.relationships().as_u64() < deleted
            {
                let subject_kind = self.store.resolve_symbol(
                    &self.txn,
                    ids.subject_kind,
                    self.symbol_generation,
                )?;
                let subject_id =
                    self.store
                        .resolve_symbol(&self.txn, ids.subject_id, self.symbol_generation)?;
                let subject = if ids.subject_relation == 0 {
                    EntityRef::new(subject_kind.as_ref(), subject_id.as_ref())?
                } else {
                    let subject_relation = self.store.resolve_symbol(
                        &self.txn,
                        ids.subject_relation,
                        self.symbol_generation,
                    )?;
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
                if tuples.len() >= limit {
                    break;
                }
            }
        }
        Ok(tuples)
    }

    fn list_resources_by_subject_inner(
        &self,
        tenant: &TenantId,
        resource_type: &Name,
        relations: &[Name],
        subject: &EntityRef,
        limit: usize,
    ) -> Result<Vec<EntityRef>, LmdbError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Some(tenant_id) =
            self.store
                .lookup_symbol(&self.txn, tenant.as_str(), self.symbol_generation)?
        else {
            return Ok(Vec::new());
        };
        let Some(subject_kind) =
            self.store
                .lookup_symbol(&self.txn, subject.kind().as_str(), self.symbol_generation)?
        else {
            return Ok(Vec::new());
        };
        let Some(subject_id) =
            self.store
                .lookup_symbol(&self.txn, subject.id(), self.symbol_generation)?
        else {
            return Ok(Vec::new());
        };
        let subject_relation = match subject.relation() {
            Some(relation) => {
                let Some(id) = self.store.lookup_symbol(
                    &self.txn,
                    relation.as_str(),
                    self.symbol_generation,
                )?
                else {
                    return Ok(Vec::new());
                };
                id
            }
            None => 0,
        };
        let Some(resource_kind) =
            self.store
                .lookup_symbol(&self.txn, resource_type.as_str(), self.symbol_generation)?
        else {
            return Ok(Vec::new());
        };

        let mut resource_ids = std::collections::BTreeSet::new();
        for relation in relations {
            let Some(relation_id) =
                self.store
                    .lookup_symbol(&self.txn, relation.as_str(), self.symbol_generation)?
            else {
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
                if decoded.created <= self.revision.relationships().as_u64()
                    && self.revision.relationships().as_u64() < deleted
                {
                    resource_ids.insert(decoded.resource_id);
                    if resource_ids.len() >= limit {
                        break;
                    }
                }
            }
            if resource_ids.len() >= limit {
                break;
            }
        }

        resource_ids
            .into_iter()
            .map(|id| {
                let id = self
                    .store
                    .resolve_symbol(&self.txn, id, self.symbol_generation)?;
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
}

struct DecodedTupleHistory {
    subject_kind: u64,
    subject_id: u64,
    subject_relation: u64,
    created: u64,
}

struct DecodedReverseHistory {
    resource_id: u64,
    created: u64,
}

fn decode_live_tuple(key: &[u8]) -> Result<TupleIds, LmdbError> {
    if key.len() != 56 {
        return Err(LmdbError::CorruptData(
            "live tuple key has the wrong length",
        ));
    }
    Ok(TupleIds {
        tenant: decode_u64(&key[..8])?,
        resource_kind: decode_u64(&key[8..16])?,
        resource_id: decode_u64(&key[16..24])?,
        relation: decode_u64(&key[24..32])?,
        subject_kind: decode_u64(&key[32..40])?,
        subject_id: decode_u64(&key[40..48])?,
        subject_relation: decode_u64(&key[48..56])?,
    })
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

fn decode_tuple_ids_history(key: &[u8]) -> Result<(TupleIds, u64), LmdbError> {
    if key.len() != 64 {
        return Err(LmdbError::CorruptData("forward key has the wrong length"));
    }
    Ok((
        TupleIds {
            tenant: decode_u64(&key[..8])?,
            resource_kind: decode_u64(&key[8..16])?,
            resource_id: decode_u64(&key[16..24])?,
            relation: decode_u64(&key[24..32])?,
            subject_kind: decode_u64(&key[32..40])?,
            subject_id: decode_u64(&key[40..48])?,
            subject_relation: decode_u64(&key[48..56])?,
        },
        decode_u64(&key[56..64])?,
    ))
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

fn delete_expired(
    database: &RawDatabase,
    txn: &mut RwTxn<'_>,
    retain_from: u64,
) -> Result<(), LmdbError> {
    let keys = database
        .iter(txn)?
        .filter_map(|entry| match entry {
            Ok((key, value)) => match decode_u64(value) {
                Ok(deleted) if deleted <= retain_from => Some(Ok(key.to_vec())),
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            },
            Err(error) => Some(Err(LmdbError::Database(error))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    for key in keys {
        database.delete(txn, &key)?;
    }
    Ok(())
}

fn model_at(database: &RawDatabase, txn: &RoTxn<'_>, revision: u64) -> Result<ModelId, LmdbError> {
    let mut active = None;
    for entry in database.iter(txn)? {
        let (key, value) = entry?;
        if decode_u64(key)? > revision {
            break;
        }
        active = Some(value);
    }
    let value = active.ok_or(LmdbError::CorruptData("model activation is missing"))?;
    let bytes: [u8; 32] = value
        .try_into()
        .map_err(|_| LmdbError::CorruptData("model ID has the wrong length"))?;
    Ok(ModelId::from_bytes(bytes))
}

fn put_model_activation(
    database: &RawDatabase,
    txn: &mut RwTxn<'_>,
    revision: u64,
    model: ModelId,
) -> Result<(), LmdbError> {
    database.put(txn, &revision.to_be_bytes(), model.as_bytes())?;
    Ok(())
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

fn remove_symbol(bucket: &[u8], target: u64) -> Result<Vec<u8>, LmdbError> {
    let mut retained = Vec::with_capacity(bucket.len());
    let mut offset = 0;
    while offset < bucket.len() {
        let start = offset;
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
        bucket
            .get(offset..end)
            .ok_or(LmdbError::CorruptData("symbol bucket is truncated"))?;
        if id != target {
            retained.extend_from_slice(&bucket[start..end]);
        }
        offset = end;
    }
    Ok(retained)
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
