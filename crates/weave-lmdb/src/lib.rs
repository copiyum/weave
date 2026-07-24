//! Durable, exact-revision relationship storage backed by LMDB.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::fs::{File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::str;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use heed::types::Bytes;
use heed::{CompactionOption, Database, Env, EnvOpenOptions, RoTxn, RwTxn, WithTls};
use weave_core::{
    AuthIr, AuthorizationRevision, EntityRef, EvaluationError, InputError,
    ModelCompatibilityReport, ModelId, Mutation, Name, RelationshipFilter, RelationshipReader,
    RelationshipSnapshot, RelationshipTuple, Revision, TenantId, compile_model,
};

const SCHEMA_VERSION: u64 = 3;
const LIVE: u64 = u64::MAX;
const DEFAULT_MAX_READERS: u32 = 512;
const DEFAULT_MAP_SIZE_64_BIT: usize = 1 << 40;
const DEFAULT_MAP_SIZE_32_BIT: usize = 1 << 30;
const DEFAULT_MAX_HISTORY_REVISIONS: u64 = 10_000;
const MAX_PRUNE_SLACK: u64 = 1_024;
const MAX_AUTO_PRUNE_RECORDS: usize = 4_096;
const MAX_MAINTENANCE_PRUNE_RECORDS: usize = 65_536;
const CACHE_SHARDS: usize = 64;
const CACHE_ENTRIES_PER_SHARD: usize = 1_024;
const MAX_COMMITTED_SYMBOLS_TO_CACHE: usize = 4_096;
const BACKUP_MAGIC: &[u8; 8] = b"WEAVEBK1";
const BACKUP_HEADER_BYTES: u64 = 96;
const LOGICAL_MAGIC: &[u8; 8] = b"WEAVELG1";
const LOGICAL_VERSION: u32 = 1;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    /// Persisted LMDB schema version.
    pub schema_version: u64,
    /// Newest complete authorization revision.
    pub latest_revision: AuthorizationRevision,
    /// Oldest relationship revision still available for exact reads.
    pub oldest_relationship_revision: Revision,
    /// Number of relationship revisions in the retained window.
    pub retained_revisions: u64,
    /// Number of currently live tuples.
    pub live_tuples: u64,
    /// Configured maximum retained relationship revisions.
    pub max_history_revisions: u64,
    /// Configured LMDB reader slots.
    pub max_readers: u32,
    /// Reader slots currently recorded by LMDB.
    pub readers: u32,
    /// Expired-history records awaiting or surviving incremental pruning.
    pub expiration_records: u64,
    /// Configured sparse LMDB map size.
    pub map_size: usize,
    /// Bytes occupied by non-free LMDB pages.
    pub used_bytes: u64,
    /// Current size of the LMDB data file.
    pub file_bytes: u64,
}

/// Result of validating a candidate model against distinct live tuple shapes.
pub type ActivationReport = ModelCompatibilityReport;

/// One persisted immutable model activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelVersion {
    /// Model identifier.
    pub id: ModelId,
    /// First retained revision where the model became active.
    pub activated_at: Revision,
    /// Canonical versioned model source.
    pub source: String,
}

/// Read-only metadata available without migration or model activation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StoreInspection {
    /// Persisted storage schema.
    pub schema_version: u64,
    /// Schema understood by this crate.
    pub current_schema_version: u64,
    /// Latest complete relationship revision, when present.
    pub latest_revision: Option<Revision>,
    /// Active model identifier, when the schema records one.
    pub active_model: Option<ModelId>,
}

/// Explicit migration decision for one store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MigrationPlan {
    /// Persisted source schema.
    pub from: u64,
    /// Target schema understood by this crate.
    pub to: u64,
    /// Whether a write migration is required.
    pub required: bool,
}

/// Bounded result of quick or full store verification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegrityReport {
    /// Exact revision verified.
    pub revision: AuthorizationRevision,
    /// Live tuples observed.
    pub live_tuples: u64,
    /// Forward history records observed.
    pub history_records: u64,
    /// Whether every checked invariant held.
    pub healthy: bool,
    /// Bounded invariant failures.
    pub findings: Vec<String>,
    /// Whether additional findings were omitted.
    pub findings_truncated: bool,
}

/// Portable logical export manifest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LogicalExportManifest {
    /// Backend-independent stream format version.
    pub format_version: u32,
    /// Exact source revision exported.
    pub revision: AuthorizationRevision,
    /// Relationship tuples in the exported snapshot.
    pub tuples: u64,
    /// BLAKE3 digest covering the logical payload.
    pub digest: [u8; 32],
}

/// Stable operational category for LMDB failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LmdbErrorKind {
    /// Caller input or operation precondition is invalid.
    Invalid,
    /// Optimistic revision changed.
    Conflict,
    /// Store capacity or host storage is exhausted.
    Capacity,
    /// Reader slots are exhausted or invalid.
    Readers,
    /// Another process resized the map and this handle must reopen.
    ReopenRequired,
    /// Persisted bytes or LMDB pages are corrupt.
    Corruption,
    /// Storage or model format is incompatible.
    Incompatible,
    /// Filesystem permissions rejected the operation.
    Permission,
    /// Other host I/O failed.
    Io,
    /// Candidate or active model is incompatible.
    Model,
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
    /// A candidate model rejects live tuple shapes.
    ModelIncompatible {
        /// Number of incompatible live tuples.
        tuples: u64,
        /// Bounded structural examples.
        samples: Vec<String>,
    },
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
    /// Backup publication never overwrites an existing artifact.
    BackupDestinationExists,
    /// Backup destination aliases a live LMDB file.
    UnsafeBackupDestination,
    /// Backup framing, identity, or checksum is invalid.
    InvalidBackup(&'static str),
    /// Logical export publication never overwrites an existing artifact.
    LogicalExportDestinationExists,
    /// Portable logical framing, identity, or checksum is invalid.
    InvalidLogicalExport(&'static str),
    /// Logical import requires a new or empty destination directory.
    LogicalImportTargetNotEmpty,
    /// A historical activation cannot be migrated without its canonical source.
    MissingModelSource(ModelId),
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
            Self::ModelIncompatible { tuples, samples } => write!(
                formatter,
                "candidate model rejects {tuples} live tuples{}",
                samples
                    .first()
                    .map_or_else(String::new, |sample| format!("; for example `{sample}`"))
            ),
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
            Self::BackupDestinationExists => {
                formatter.write_str("backup destination already exists")
            }
            Self::UnsafeBackupDestination => {
                formatter.write_str("backup destination aliases the live LMDB store")
            }
            Self::InvalidBackup(message) => write!(formatter, "backup is invalid: {message}"),
            Self::LogicalExportDestinationExists => {
                formatter.write_str("logical export destination already exists")
            }
            Self::InvalidLogicalExport(message) => {
                write!(formatter, "logical export is invalid: {message}")
            }
            Self::LogicalImportTargetNotEmpty => {
                formatter.write_str("logical import target must be empty")
            }
            Self::MissingModelSource(model) => {
                write!(
                    formatter,
                    "canonical source is unavailable for historical model `{model}`"
                )
            }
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
            | Self::ModelIncompatible { .. }
            | Self::RevisionConflict { .. }
            | Self::BatchTooLarge
            | Self::RestoreTargetNotEmpty
            | Self::BackupDestinationExists
            | Self::UnsafeBackupDestination
            | Self::InvalidBackup(_)
            | Self::LogicalExportDestinationExists
            | Self::InvalidLogicalExport(_)
            | Self::LogicalImportTargetNotEmpty
            | Self::MissingModelSource(_) => None,
        }
    }
}

impl LmdbError {
    /// Returns the stable operational category.
    #[must_use]
    pub fn kind(&self) -> LmdbErrorKind {
        match self {
            Self::InvalidTuple(_)
            | Self::InvalidOption(_)
            | Self::BatchTooLarge
            | Self::RestoreTargetNotEmpty
            | Self::BackupDestinationExists
            | Self::UnsafeBackupDestination
            | Self::LogicalExportDestinationExists
            | Self::LogicalImportTargetNotEmpty => LmdbErrorKind::Invalid,
            Self::RevisionConflict { .. } => LmdbErrorKind::Conflict,
            Self::CorruptData(_) | Self::InvalidBackup(_) | Self::InvalidLogicalExport(_) => {
                LmdbErrorKind::Corruption
            }
            Self::IncompatibleSchema(_) | Self::MissingModelSource(_) => {
                LmdbErrorKind::Incompatible
            }
            Self::ModelMismatch | Self::ModelIncompatible { .. } => LmdbErrorKind::Model,
            Self::RevisionExhausted => LmdbErrorKind::Capacity,
            Self::Io(error) => io_error_kind(error),
            Self::Database(heed::Error::Io(error)) => io_error_kind(error),
            Self::Database(heed::Error::Mdb(error)) => match error {
                heed::MdbError::MapFull
                | heed::MdbError::DbsFull
                | heed::MdbError::TxnFull
                | heed::MdbError::CursorFull
                | heed::MdbError::PageFull => LmdbErrorKind::Capacity,
                heed::MdbError::ReadersFull
                | heed::MdbError::TlsFull
                | heed::MdbError::BadRslot => LmdbErrorKind::Readers,
                heed::MdbError::MapResized => LmdbErrorKind::ReopenRequired,
                heed::MdbError::PageNotFound
                | heed::MdbError::Corrupted
                | heed::MdbError::Invalid => LmdbErrorKind::Corruption,
                heed::MdbError::VersionMismatch | heed::MdbError::Incompatible => {
                    LmdbErrorKind::Incompatible
                }
                _ => LmdbErrorKind::Io,
            },
            Self::Database(_) => LmdbErrorKind::Io,
        }
    }

    /// Returns whether storage capacity is exhausted.
    #[must_use]
    pub fn is_capacity_exhausted(&self) -> bool {
        self.kind() == LmdbErrorKind::Capacity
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
    symbol_refs: RawDatabase,
    models: RawDatabase,
    model_activations: RawDatabase,
    tuple_shapes: RawDatabase,
    expirations: RawDatabase,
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
        let path = path.as_ref().to_path_buf();
        let existing = path.join("data.mdb").is_file();
        std::fs::create_dir_all(&path)?;
        let env = open_environment(&path, options)?;
        let databases = if existing {
            Self::open_databases(&env)?
        } else {
            Self::create_databases(&env, model)?
        };
        let store = Self::from_parts(path, env, databases, options)?;
        let active = store.stats()?.latest_revision;
        if active.model() != model.id() {
            return Err(LmdbError::ModelMismatch);
        }
        let stored = store.model(active.model())?;
        if stored.id() != model.id() {
            return Err(LmdbError::CorruptData(
                "active model source does not match its identifier",
            ));
        }
        Ok(store)
    }

    /// Opens an initialized store and resolves models from the store itself.
    pub fn open_stored(path: impl AsRef<Path>, options: LmdbOptions) -> Result<Self, LmdbError> {
        let path = path.as_ref().to_path_buf();
        if !path.join("data.mdb").is_file() {
            return Err(LmdbError::InvalidOption(
                "LMDB store does not exist at the requested path",
            ));
        }
        let env = open_environment(&path, options)?;
        let databases = Self::open_databases(&env)?;
        Self::from_parts(path, env, databases, options)
    }

    /// Inspects store identity without migration or model activation.
    pub fn inspect(
        path: impl AsRef<Path>,
        options: LmdbOptions,
    ) -> Result<StoreInspection, LmdbError> {
        let path = path.as_ref();
        if !path.join("data.mdb").is_file() {
            return Err(LmdbError::InvalidOption(
                "LMDB store does not exist at the requested path",
            ));
        }
        let env = open_environment(path, options)?;
        let txn = env.read_txn()?;
        let metadata = open_database(&env, &txn, "metadata")?;
        let schema_version = read_u64(&metadata, &txn, VERSION)?
            .ok_or(LmdbError::CorruptData("schema version is missing"))?;
        let latest_revision = read_u64(&metadata, &txn, LATEST_REVISION)?.map(Revision::from_u64);
        let active_model = if schema_version >= 2 {
            let activations = open_database(&env, &txn, "model_activations")?;
            latest_revision
                .map(|revision| model_at(&activations, &txn, revision.as_u64()))
                .transpose()?
        } else {
            None
        };
        Ok(StoreInspection {
            schema_version,
            current_schema_version: SCHEMA_VERSION,
            latest_revision,
            active_model,
        })
    }

    /// Plans the supported sequential migration without writing.
    pub fn plan_migration(
        path: impl AsRef<Path>,
        options: LmdbOptions,
    ) -> Result<MigrationPlan, LmdbError> {
        let inspection = Self::inspect(path, options)?;
        if !(1..=SCHEMA_VERSION).contains(&inspection.schema_version) {
            return Err(LmdbError::IncompatibleSchema(inspection.schema_version));
        }
        Ok(MigrationPlan {
            from: inspection.schema_version,
            to: SCHEMA_VERSION,
            required: inspection.schema_version != SCHEMA_VERSION,
        })
    }

    /// Explicitly migrates a supported legacy schema in one atomic writer transaction.
    pub fn migrate(
        path: impl AsRef<Path>,
        model: &AuthIr,
        options: LmdbOptions,
    ) -> Result<Self, LmdbError> {
        let path = path.as_ref().to_path_buf();
        let plan = Self::plan_migration(&path, options)?;
        if !plan.required {
            return Self::open_with_options(path, model, options);
        }

        let env = open_environment(&path, options)?;
        let spool_path =
            temporary_path(path.parent().unwrap_or_else(|| Path::new(".")), "migration");
        let result = (|| {
            let mut txn = env.write_txn()?;
            let databases = Databases {
                forward: env.create_database(&mut txn, Some("forward"))?,
                reverse: env.create_database(&mut txn, Some("reverse"))?,
                live_tuples: env.create_database(&mut txn, Some("live_tuples"))?,
                symbols_by_hash: env.create_database(&mut txn, Some("symbols_by_hash"))?,
                symbols_by_id: env.create_database(&mut txn, Some("symbols_by_id"))?,
                symbol_refs: env.create_database(&mut txn, Some("symbol_refs"))?,
                models: env.create_database(&mut txn, Some("models"))?,
                model_activations: env.create_database(&mut txn, Some("model_activations"))?,
                tuple_shapes: env.create_database(&mut txn, Some("tuple_shapes"))?,
                expirations: env.create_database(&mut txn, Some("expirations"))?,
                metadata: env.create_database(&mut txn, Some("metadata"))?,
            };
            let latest = read_u64(&databases.metadata, &txn, LATEST_REVISION)?
                .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
            if plan.from == 1 {
                put_model_activation(&databases.model_activations, &mut txn, 0, model.id())?;
                put_u64(&databases.metadata, &mut txn, OLDEST_REVISION, 0)?;
                put_u64(&databases.metadata, &mut txn, SYMBOL_GENERATION, 0)?;
            } else {
                for entry in databases.model_activations.iter(&txn)? {
                    let (_, value) = entry?;
                    let bytes: [u8; 32] = value
                        .try_into()
                        .map_err(|_| LmdbError::CorruptData("model ID has the wrong length"))?;
                    let id = ModelId::from_bytes(bytes);
                    if id != model.id() {
                        return Err(LmdbError::MissingModelSource(id));
                    }
                }
            }
            if model_at(&databases.model_activations, &txn, latest)? != model.id() {
                return Err(LmdbError::ModelMismatch);
            }

            let mut spool = private_file(&spool_path)?;
            for entry in databases.forward.iter(&txn)? {
                let (key, value) = entry?;
                spool.write_all(b"F")?;
                spool.write_all(key)?;
                spool.write_all(value)?;
            }
            for entry in databases.live_tuples.iter(&txn)? {
                let (key, _) = entry?;
                spool.write_all(b"L")?;
                spool.write_all(key)?;
            }
            spool.seek(SeekFrom::Start(0))?;
            loop {
                let mut kind = [0_u8; 1];
                if spool.read(&mut kind)? == 0 {
                    break;
                }
                match &kind {
                    b"F" => {
                        let mut key = [0_u8; 64];
                        let mut value = [0_u8; 8];
                        spool.read_exact(&mut key)?;
                        spool.read_exact(&mut value)?;
                        let (ids, created) = decode_tuple_ids_history(&key)?;
                        let deleted = decode_u64(&value)?;
                        for symbol in ids.symbols().into_iter().filter(|symbol| *symbol != 0) {
                            increment_count(
                                &databases.symbol_refs,
                                &mut txn,
                                &symbol.to_be_bytes(),
                            )?;
                        }
                        if deleted != LIVE {
                            databases.expirations.put(
                                &mut txn,
                                &expiration_key(deleted, ids, created),
                                b"\0",
                            )?;
                        }
                    }
                    b"L" => {
                        let mut key = [0_u8; 56];
                        spool.read_exact(&mut key)?;
                        let ids = decode_live_tuple(&key)?;
                        increment_count(&databases.tuple_shapes, &mut txn, &ids.shape_key())?;
                    }
                    _ => return Err(LmdbError::CorruptData("migration spool is invalid")),
                }
            }
            databases.models.put(
                &mut txn,
                model.id().as_bytes(),
                model.canonical_text().as_bytes(),
            )?;
            put_u64(&databases.metadata, &mut txn, VERSION, SCHEMA_VERSION)?;
            test_kill_point("migration-before-commit");
            txn.commit()?;
            test_kill_point("migration-after-commit");
            Ok(())
        })();
        let _ = std::fs::remove_file(&spool_path);
        result?;
        drop(env);
        Self::open_with_options(path, model, options)
    }

    fn from_parts(
        path: PathBuf,
        env: Env,
        databases: Databases,
        options: LmdbOptions,
    ) -> Result<Self, LmdbError> {
        let read_txn = env.read_txn()?;
        let latest = read_u64(&databases.metadata, &read_txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        let symbol_generation = read_u64(&databases.metadata, &read_txn, SYMBOL_GENERATION)?
            .ok_or(LmdbError::CorruptData("symbol generation is missing"))?;
        drop(read_txn);

        Ok(Self {
            path,
            env,
            databases,
            latest: AtomicU64::new(latest),
            symbol_generation: AtomicU64::new(symbol_generation),
            max_history_revisions: options.max_history_revisions,
            symbols: Box::new(SymbolCache::default()),
        })
    }

    fn create_databases(env: &Env, model: &AuthIr) -> Result<Databases, LmdbError> {
        let mut txn = env.write_txn()?;
        let databases = Databases {
            forward: env.create_database(&mut txn, Some("forward"))?,
            reverse: env.create_database(&mut txn, Some("reverse"))?,
            live_tuples: env.create_database(&mut txn, Some("live_tuples"))?,
            symbols_by_hash: env.create_database(&mut txn, Some("symbols_by_hash"))?,
            symbols_by_id: env.create_database(&mut txn, Some("symbols_by_id"))?,
            symbol_refs: env.create_database(&mut txn, Some("symbol_refs"))?,
            models: env.create_database(&mut txn, Some("models"))?,
            model_activations: env.create_database(&mut txn, Some("model_activations"))?,
            tuple_shapes: env.create_database(&mut txn, Some("tuple_shapes"))?,
            expirations: env.create_database(&mut txn, Some("expirations"))?,
            metadata: env.create_database(&mut txn, Some("metadata"))?,
        };
        put_u64(&databases.metadata, &mut txn, VERSION, SCHEMA_VERSION)?;
        put_u64(&databases.metadata, &mut txn, LATEST_REVISION, 0)?;
        put_u64(&databases.metadata, &mut txn, OLDEST_REVISION, 0)?;
        put_u64(&databases.metadata, &mut txn, NEXT_SYMBOL, 1)?;
        put_u64(&databases.metadata, &mut txn, SYMBOL_GENERATION, 0)?;
        databases.models.put(
            &mut txn,
            model.id().as_bytes(),
            model.canonical_text().as_bytes(),
        )?;
        put_model_activation(&databases.model_activations, &mut txn, 0, model.id())?;
        txn.commit()?;
        Ok(databases)
    }

    fn open_databases(env: &Env) -> Result<Databases, LmdbError> {
        let txn = env.read_txn()?;
        let metadata = open_database(env, &txn, "metadata")?;
        let version = read_u64(&metadata, &txn, VERSION)?
            .ok_or(LmdbError::CorruptData("schema version is missing"))?;
        if version != SCHEMA_VERSION {
            return Err(LmdbError::IncompatibleSchema(version));
        }
        let databases = Databases {
            forward: open_database(env, &txn, "forward")?,
            reverse: open_database(env, &txn, "reverse")?,
            live_tuples: open_database(env, &txn, "live_tuples")?,
            symbols_by_hash: open_database(env, &txn, "symbols_by_hash")?,
            symbols_by_id: open_database(env, &txn, "symbols_by_id")?,
            symbol_refs: open_database(env, &txn, "symbol_refs")?,
            models: open_database(env, &txn, "models")?,
            model_activations: open_database(env, &txn, "model_activations")?,
            tuple_shapes: open_database(env, &txn, "tuple_shapes")?,
            expirations: open_database(env, &txn, "expirations")?,
            metadata,
        };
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

    /// Resolves and verifies one immutable model stored by identifier.
    pub fn model(&self, id: ModelId) -> Result<AuthIr, LmdbError> {
        let txn = self.env.read_txn()?;
        let source = self
            .databases
            .models
            .get(&txn, id.as_bytes())?
            .ok_or(LmdbError::CorruptData("model source is missing"))?;
        let source = str::from_utf8(source)
            .map_err(|_| LmdbError::CorruptData("model source is not UTF-8"))?;
        let model = compile_model(source)
            .map_err(|_| LmdbError::CorruptData("stored model source does not compile"))?;
        if model.id() != id {
            return Err(LmdbError::CorruptData(
                "stored model source does not match its identifier",
            ));
        }
        Ok(model)
    }

    /// Resolves the exact model active at one retained authorization revision.
    pub fn model_at_revision(&self, revision: AuthorizationRevision) -> Result<AuthIr, LmdbError> {
        let txn = self.env.read_txn()?;
        let model = model_at(
            &self.databases.model_activations,
            &txn,
            revision.relationships().as_u64(),
        )?;
        if model != revision.model() {
            return Err(LmdbError::ModelMismatch);
        }
        drop(txn);
        self.model(model)
    }

    /// Publishes one atomic, checksummed, self-contained compact backup.
    pub fn backup(&self, path: impl AsRef<Path>) -> Result<AuthorizationRevision, LmdbError> {
        let path = path.as_ref();
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        if path.exists() {
            let destination = std::fs::canonicalize(path)?;
            let data = std::fs::canonicalize(self.path.join("data.mdb"))?;
            let lock = std::fs::canonicalize(self.path.join("lock.mdb"))?;
            if destination == data || destination == lock {
                return Err(LmdbError::UnsafeBackupDestination);
            }
            return Err(LmdbError::BackupDestinationExists);
        }

        let temporary_store = temporary_path(parent, "backup-store");
        let temporary_bundle = temporary_path(parent, "backup");
        std::fs::create_dir(&temporary_store)?;
        let result = (|| {
            let copied = self
                .env
                .copy_to_path(temporary_store.join("data.mdb"), CompactionOption::Enabled)?;
            copied.sync_all()?;
            set_private_permissions(&temporary_store.join("data.mdb"))?;

            let options = LmdbOptions::new()
                .map_size(self.env.info().map_size)
                .max_history_revisions(self.max_history_revisions);
            let copy = Self::open_stored(&temporary_store, options)?;
            let revision = copy.stats()?.latest_revision;
            copy.model(revision.model())?;
            drop(copy);

            let data_path = temporary_store.join("data.mdb");
            let data_len = std::fs::metadata(&data_path)?.len();
            let digest = hash_file(&data_path)?;
            let mut bundle = private_file(&temporary_bundle)?;
            write_backup_header(
                &mut bundle,
                BackupHeader {
                    schema: SCHEMA_VERSION,
                    revision,
                    data_len,
                    digest,
                },
            )?;
            let mut data = File::open(data_path)?;
            std::io::copy(&mut data, &mut bundle)?;
            bundle.sync_all()?;
            test_kill_point("backup-before-publish");
            std::fs::rename(&temporary_bundle, path)?;
            test_kill_point("backup-after-publish");
            sync_directory(parent)?;
            Ok(revision)
        })();
        let _ = std::fs::remove_file(&temporary_bundle);
        let _ = std::fs::remove_dir_all(&temporary_store);
        result
    }

    /// Streams one exact snapshot into a portable, checksummed logical file.
    pub fn export_logical(
        &self,
        path: impl AsRef<Path>,
        revision: Option<AuthorizationRevision>,
    ) -> Result<LogicalExportManifest, LmdbError> {
        let path = path.as_ref();
        if path.exists() {
            return Err(LmdbError::LogicalExportDestinationExists);
        }
        let revision = revision.unwrap_or(self.stats()?.latest_revision);
        let model = self.model_at_revision(revision)?;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let temporary = temporary_path(parent, "logical-export");
        let result = (|| {
            let mut file = private_file(&temporary)?;
            let mut hasher = blake3::Hasher::new();
            write_logical_chunk(&mut file, &mut hasher, LOGICAL_MAGIC)?;
            write_logical_chunk(&mut file, &mut hasher, &LOGICAL_VERSION.to_be_bytes())?;
            write_logical_chunk(&mut file, &mut hasher, revision.model().as_bytes())?;
            write_logical_chunk(
                &mut file,
                &mut hasher,
                &revision.relationships().as_u64().to_be_bytes(),
            )?;
            write_logical_field(&mut file, &mut hasher, model.canonical_text().as_bytes())?;

            let txn = self.env.read_txn()?;
            let generation = read_u64(&self.databases.metadata, &txn, SYMBOL_GENERATION)?
                .ok_or(LmdbError::CorruptData("symbol generation is missing"))?;
            let requested = revision.relationships().as_u64();
            let mut tuples = 0_u64;
            for entry in self.databases.forward.iter(&txn)? {
                let (key, deleted) = entry?;
                let (ids, created) = decode_tuple_ids_history(key)?;
                if created <= requested && requested < decode_u64(deleted)? {
                    let tuple = self.tuple_from_ids(&txn, ids, generation)?;
                    write_logical_chunk(&mut file, &mut hasher, &[1])?;
                    let resource = tuple.resource().to_string();
                    let subject = tuple.subject().to_string();
                    for field in [
                        tuple.tenant().as_str(),
                        resource.as_str(),
                        tuple.relation().as_str(),
                        subject.as_str(),
                    ] {
                        write_logical_field(&mut file, &mut hasher, field.as_bytes())?;
                    }
                    tuples = tuples.checked_add(1).ok_or(LmdbError::RevisionExhausted)?;
                }
            }
            drop(txn);
            write_logical_chunk(&mut file, &mut hasher, &[0])?;
            write_logical_chunk(&mut file, &mut hasher, &tuples.to_be_bytes())?;
            let digest = *hasher.finalize().as_bytes();
            file.write_all(&digest)?;
            file.sync_all()?;
            test_kill_point("logical-export-before-publish");
            std::fs::rename(&temporary, path)?;
            test_kill_point("logical-export-after-publish");
            sync_directory(parent)?;
            Ok(LogicalExportManifest {
                format_version: LOGICAL_VERSION,
                revision,
                tuples,
                digest,
            })
        })();
        let _ = std::fs::remove_file(&temporary);
        result
    }

    /// Imports a portable logical snapshot into a new store and publishes it atomically.
    pub fn import_logical(
        source: impl AsRef<Path>,
        target: impl AsRef<Path>,
        options: LmdbOptions,
    ) -> Result<(Self, LogicalExportManifest), LmdbError> {
        let source = source.as_ref();
        let target = target.as_ref();
        if target.exists() && std::fs::read_dir(target)?.next().is_some() {
            return Err(LmdbError::LogicalImportTargetNotEmpty);
        }
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let staging = temporary_path(parent, "logical-import");
        std::fs::create_dir(&staging)?;
        let result = (|| {
            let mut file = File::open(source)?;
            let mut hasher = blake3::Hasher::new();
            let magic = read_logical_array::<8>(&mut file, &mut hasher)?;
            if &magic != LOGICAL_MAGIC {
                return Err(LmdbError::InvalidLogicalExport("magic does not match"));
            }
            let version = u32::from_be_bytes(read_logical_array(&mut file, &mut hasher)?);
            if version != LOGICAL_VERSION {
                return Err(LmdbError::InvalidLogicalExport(
                    "format version is unsupported",
                ));
            }
            let model_id = ModelId::from_bytes(read_logical_array(&mut file, &mut hasher)?);
            let relationship_revision =
                u64::from_be_bytes(read_logical_array(&mut file, &mut hasher)?);
            let model_source = read_logical_field(&mut file, &mut hasher, 256 * 1024)?;
            let model_source = str::from_utf8(&model_source)
                .map_err(|_| LmdbError::InvalidLogicalExport("model source is not UTF-8"))?;
            let model = compile_model(model_source)
                .map_err(|_| LmdbError::InvalidLogicalExport("model source does not compile"))?;
            if model.id() != model_id {
                return Err(LmdbError::InvalidLogicalExport(
                    "model source does not match its identifier",
                ));
            }

            let store = Self::open_with_options(&staging, &model, options)?;
            let mut mutations = Vec::with_capacity(10_000);
            let mut tuples = 0_u64;
            loop {
                let tag = read_logical_array::<1>(&mut file, &mut hasher)?[0];
                if tag == 0 {
                    break;
                }
                if tag != 1 {
                    return Err(LmdbError::InvalidLogicalExport("record tag is unsupported"));
                }
                let tenant = logical_text(read_logical_field(&mut file, &mut hasher, 512)?)?;
                let resource = logical_text(read_logical_field(&mut file, &mut hasher, 1_024)?)?;
                let relation = logical_text(read_logical_field(&mut file, &mut hasher, 512)?)?;
                let subject = logical_text(read_logical_field(&mut file, &mut hasher, 1_024)?)?;
                mutations.push(Mutation::Touch(RelationshipTuple::new(
                    TenantId::new(tenant)?,
                    parse_entity_ref(resource)?,
                    relation,
                    parse_entity_ref(subject)?,
                )?));
                tuples = tuples.checked_add(1).ok_or(LmdbError::RevisionExhausted)?;
                if mutations.len() == 10_000 {
                    store.write(&model, &mutations)?;
                    mutations.clear();
                }
            }
            let declared = u64::from_be_bytes(read_logical_array(&mut file, &mut hasher)?);
            let digest = read_exact_array::<32>(&mut file)?;
            if file.read(&mut [0_u8; 1])? != 0 {
                return Err(LmdbError::InvalidLogicalExport(
                    "trailing bytes follow checksum",
                ));
            }
            if declared != tuples || digest != *hasher.finalize().as_bytes() {
                return Err(LmdbError::InvalidLogicalExport(
                    "tuple count or checksum does not match",
                ));
            }
            if !mutations.is_empty() {
                store.write(&model, &mutations)?;
            }
            if !store.verify_integrity(true)?.healthy {
                return Err(LmdbError::InvalidLogicalExport(
                    "imported store failed integrity verification",
                ));
            }
            drop(store);
            if target.exists() {
                std::fs::remove_dir(target)?;
            }
            test_kill_point("logical-import-before-publish");
            std::fs::rename(&staging, target)?;
            test_kill_point("logical-import-after-publish");
            sync_directory(parent)?;
            let store = Self::open_with_options(target, &model, options)?;
            Ok((
                store,
                LogicalExportManifest {
                    format_version: version,
                    revision: AuthorizationRevision::new(
                        model_id,
                        Revision::from_u64(relationship_revision),
                    ),
                    tuples,
                    digest,
                },
            ))
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        result
    }

    /// Restores and verifies a backup before atomically publishing the target.
    pub fn restore(
        backup: impl AsRef<Path>,
        target: impl AsRef<Path>,
        options: LmdbOptions,
    ) -> Result<Self, LmdbError> {
        let backup = backup.as_ref();
        let target = target.as_ref();
        if target.exists() && std::fs::read_dir(target)?.next().is_some() {
            return Err(LmdbError::RestoreTargetNotEmpty);
        }
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let staging = temporary_path(parent, "restore");
        std::fs::create_dir(&staging)?;
        let result = (|| {
            let header = extract_backup(backup, &staging.join("data.mdb"))?;
            let staged = Self::open_stored(&staging, options)?;
            let actual = staged.stats()?.latest_revision;
            if header.schema != SCHEMA_VERSION || actual != header.revision {
                return Err(LmdbError::InvalidBackup(
                    "stored schema or revision does not match the header",
                ));
            }
            staged.model(actual.model())?;
            if !staged.verify_integrity(true)?.healthy {
                return Err(LmdbError::InvalidBackup(
                    "store integrity verification failed",
                ));
            }
            drop(staged);

            if target.exists() {
                std::fs::remove_dir(target)?;
            }
            test_kill_point("restore-before-publish");
            std::fs::rename(&staging, target)?;
            test_kill_point("restore-after-publish");
            sync_directory(parent)?;
            Self::open_stored(target, options)
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        result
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
        let expiration_records = self.databases.expirations.len(&txn)?;
        drop(txn);
        let file_bytes = std::fs::metadata(self.path.join("data.mdb"))?.len();
        let info = self.env.info();
        Ok(LmdbStats {
            schema_version: SCHEMA_VERSION,
            latest_revision: AuthorizationRevision::new(model, Revision::from_u64(latest)),
            oldest_relationship_revision: Revision::from_u64(oldest),
            retained_revisions: latest.saturating_sub(oldest).saturating_add(1),
            live_tuples,
            max_history_revisions: self.max_history_revisions,
            max_readers: info.maximum_number_of_readers,
            readers: info.number_of_readers,
            expiration_records,
            map_size: info.map_size,
            used_bytes: self.env.non_free_pages_size()?,
            file_bytes,
        })
    }

    /// Clears reader slots left behind by terminated processes.
    pub fn clear_stale_readers(&self) -> Result<usize, LmdbError> {
        self.env.clear_stale_readers().map_err(LmdbError::from)
    }

    /// Verifies metadata only, or every durable cross-index invariant.
    pub fn verify_integrity(&self, full: bool) -> Result<IntegrityReport, LmdbError> {
        let txn = self.env.read_txn()?;
        let latest = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        let oldest = read_u64(&self.databases.metadata, &txn, OLDEST_REVISION)?
            .ok_or(LmdbError::CorruptData("oldest revision is missing"))?;
        let model_id = model_at(&self.databases.model_activations, &txn, latest)?;
        let revision = AuthorizationRevision::new(model_id, Revision::from_u64(latest));
        let mut report = IntegrityReport {
            revision,
            live_tuples: self.databases.live_tuples.len(&txn)?,
            history_records: self.databases.forward.len(&txn)?,
            healthy: true,
            findings: Vec::new(),
            findings_truncated: false,
        };
        if oldest > latest {
            record_finding(&mut report, "oldest revision exceeds latest revision");
        }

        let mut models = BTreeMap::new();
        for entry in self.databases.models.iter(&txn)? {
            let (key, source) = entry?;
            let Ok(bytes) = <[u8; 32]>::try_from(key) else {
                record_finding(&mut report, "model key has the wrong length");
                continue;
            };
            let id = ModelId::from_bytes(bytes);
            let Ok(source) = str::from_utf8(source) else {
                record_finding(&mut report, format!("model `{id}` source is not UTF-8"));
                continue;
            };
            match compile_model(source) {
                Ok(model) if model.id() == id => {
                    models.insert(id, model);
                }
                Ok(_) => record_finding(
                    &mut report,
                    format!("model `{id}` source hashes to a different identifier"),
                ),
                Err(_) => {
                    record_finding(&mut report, format!("model `{id}` source does not compile"))
                }
            }
        }
        if !models.contains_key(&model_id) {
            record_finding(&mut report, "active model source is unavailable");
        }
        for entry in self.databases.model_activations.iter(&txn)? {
            let (key, value) = entry?;
            if decode_u64(key).is_err() {
                record_finding(&mut report, "model activation revision is malformed");
            }
            match <[u8; 32]>::try_from(value) {
                Ok(bytes) if models.contains_key(&ModelId::from_bytes(bytes)) => {}
                Ok(bytes) => record_finding(
                    &mut report,
                    format!(
                        "activation references missing model `{}`",
                        ModelId::from_bytes(bytes)
                    ),
                ),
                Err(_) => record_finding(&mut report, "model activation ID is malformed"),
            }
        }
        if !full {
            return Ok(report);
        }

        let generation = read_u64(&self.databases.metadata, &txn, SYMBOL_GENERATION)?
            .ok_or(LmdbError::CorruptData("symbol generation is missing"))?;
        let mut expected_symbols = HashMap::<u64, u64>::new();
        for entry in self.databases.forward.iter(&txn)? {
            let (key, deleted) = entry?;
            let (ids, created) = match decode_tuple_ids_history(key) {
                Ok(value) => value,
                Err(error) => {
                    record_finding(&mut report, error.to_string());
                    continue;
                }
            };
            let deleted = match decode_u64(deleted) {
                Ok(value) => value,
                Err(error) => {
                    record_finding(&mut report, error.to_string());
                    continue;
                }
            };
            for symbol in ids.symbols().into_iter().filter(|symbol| *symbol != 0) {
                *expected_symbols.entry(symbol).or_default() += 1;
            }
            if self
                .databases
                .reverse
                .get(&txn, &ids.reverse_key(created))?
                .is_none_or(|value| decode_u64(value).ok() != Some(deleted))
            {
                record_finding(&mut report, "forward record has no matching reverse record");
            }
            if deleted == LIVE {
                if read_u64(&self.databases.live_tuples, &txn, ids.live_key())? != Some(created) {
                    record_finding(
                        &mut report,
                        "live history record has no matching live tuple",
                    );
                }
            } else if self
                .databases
                .expirations
                .get(&txn, &expiration_key(deleted, ids, created))?
                .is_none()
            {
                record_finding(
                    &mut report,
                    "deleted history record has no expiration entry",
                );
            }
        }

        let active_model = models.get(&model_id);
        let mut expected_shapes = HashMap::<[u8; 32], u64>::new();
        for entry in self.databases.live_tuples.iter(&txn)? {
            let (key, created) = entry?;
            let ids = match decode_live_tuple(key) {
                Ok(ids) => ids,
                Err(error) => {
                    record_finding(&mut report, error.to_string());
                    continue;
                }
            };
            let created = match decode_u64(created) {
                Ok(value) => value,
                Err(error) => {
                    record_finding(&mut report, error.to_string());
                    continue;
                }
            };
            *expected_shapes.entry(ids.shape_key()).or_default() += 1;
            if self
                .databases
                .forward
                .get(&txn, &ids.history_key(created))?
                .is_none_or(|value| decode_u64(value).ok() != Some(LIVE))
            {
                record_finding(&mut report, "live tuple has no live forward record");
            }
            if let Some(model) = active_model {
                match self.tuple_from_ids(&txn, ids, generation) {
                    Ok(tuple) if model.validate_tuple(&tuple).is_ok() => {}
                    Ok(_) => record_finding(
                        &mut report,
                        "live tuple is incompatible with the active model",
                    ),
                    Err(error) => record_finding(&mut report, error.to_string()),
                }
            }
        }

        for entry in self.databases.reverse.iter(&txn)? {
            let (key, deleted) = entry?;
            let Ok((ids, created)) = decode_reverse_ids_history(key) else {
                record_finding(&mut report, "reverse history key is malformed");
                continue;
            };
            if self
                .databases
                .forward
                .get(&txn, &ids.history_key(created))?
                .is_none_or(|value| value != deleted)
            {
                record_finding(&mut report, "reverse record has no matching forward record");
            }
        }

        for entry in self.databases.symbol_refs.iter(&txn)? {
            let (key, value) = entry?;
            let id = decode_u64(key)?;
            let actual = decode_u64(value)?;
            if expected_symbols.remove(&id) != Some(actual) {
                record_finding(&mut report, "symbol reference count is inconsistent");
            }
            if self.databases.symbols_by_id.get(&txn, key)?.is_none() {
                record_finding(&mut report, "reference count points to a missing symbol");
            }
        }
        if !expected_symbols.is_empty() {
            record_finding(
                &mut report,
                "one or more symbol reference counts are missing",
            );
        }

        for entry in self.databases.tuple_shapes.iter(&txn)? {
            let (key, value) = entry?;
            let shape = match <[u8; 32]>::try_from(key) {
                Ok(shape) => shape,
                Err(_) => {
                    record_finding(&mut report, "tuple shape key is malformed");
                    continue;
                }
            };
            let actual = decode_u64(value)?;
            if expected_shapes.remove(&shape) != Some(actual) {
                record_finding(&mut report, "tuple shape count is inconsistent");
            }
        }
        if !expected_shapes.is_empty() {
            record_finding(&mut report, "one or more tuple shape counts are missing");
        }

        for entry in self.databases.symbols_by_id.iter(&txn)? {
            let (key, text) = entry?;
            let id = decode_u64(key)?;
            let text =
                str::from_utf8(text).map_err(|_| LmdbError::CorruptData("symbol is not UTF-8"))?;
            let hash = blake3::hash(text.as_bytes());
            let bucket = self.databases.symbols_by_hash.get(&txn, hash.as_bytes())?;
            if bucket
                .map(|bucket| find_symbol(bucket, text))
                .transpose()?
                .flatten()
                != Some(id)
            {
                record_finding(&mut report, "symbol hash and ID indexes disagree");
            }
        }
        Ok(report)
    }

    /// Immediately prunes history outside the configured retention window.
    pub fn prune_history(&self) -> Result<Revision, LmdbError> {
        loop {
            let mut txn = self.env.write_txn()?;
            let latest = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)?
                .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
            let retain_from = latest.saturating_sub(self.max_history_revisions - 1);
            let (generation, oldest) =
                self.prune_before(&mut txn, retain_from, MAX_MAINTENANCE_PRUNE_RECORDS)?;
            txn.commit()?;
            self.clear_symbol_cache();
            self.symbol_generation.store(generation, Ordering::Release);
            if oldest >= retain_from {
                return Ok(Revision::from_u64(oldest));
            }
        }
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
        if let Some(expected) = expected {
            if expected != actual {
                return Err(LmdbError::RevisionConflict { expected, actual });
            }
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

    /// Lists retained immutable model activations in revision order.
    pub fn model_history(
        &self,
        after: Option<Revision>,
        limit: usize,
    ) -> Result<Vec<ModelVersion>, LmdbError> {
        if limit == 0 || limit > 1_024 {
            return Err(LmdbError::InvalidOption(
                "model history limit must be between 1 and 1024",
            ));
        }
        let txn = self.env.read_txn()?;
        let mut versions = Vec::new();
        for entry in self.databases.model_activations.iter(&txn)? {
            let (key, value) = entry?;
            let activated_at = Revision::from_u64(decode_u64(key)?);
            if after.is_some_and(|revision| activated_at <= revision) {
                continue;
            }
            let bytes: [u8; 32] = value
                .try_into()
                .map_err(|_| LmdbError::CorruptData("model ID has the wrong length"))?;
            let id = ModelId::from_bytes(bytes);
            let source = self
                .databases
                .models
                .get(&txn, id.as_bytes())?
                .ok_or(LmdbError::CorruptData("model source is missing"))?;
            let source = str::from_utf8(source)
                .map_err(|_| LmdbError::CorruptData("model source is not UTF-8"))?
                .to_owned();
            versions.push(ModelVersion {
                id,
                activated_at,
                source,
            });
            if versions.len() == limit {
                break;
            }
        }
        Ok(versions)
    }

    /// Validates a candidate model without mutating the store.
    pub fn activation_dry_run(&self, model: &AuthIr) -> Result<ActivationReport, LmdbError> {
        let txn = self.env.read_txn()?;
        let generation = self.refresh_symbol_cache(&txn)?;
        self.validate_model_shapes(&txn, model, generation)
    }

    /// Atomically activates a candidate model at one exact expected revision.
    pub fn activate_model(
        &self,
        model: &AuthIr,
        expected: AuthorizationRevision,
    ) -> Result<AuthorizationRevision, LmdbError> {
        let mut txn = self.env.write_txn()?;
        let symbol_generation = self.refresh_symbol_cache(&txn)?;
        let latest = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)?
            .ok_or(LmdbError::CorruptData("latest revision is missing"))?;
        let active_model = model_at(&self.databases.model_activations, &txn, latest)?;
        let actual = AuthorizationRevision::new(active_model, Revision::from_u64(latest));
        if expected != actual {
            return Err(LmdbError::RevisionConflict { expected, actual });
        }
        if active_model == model.id() {
            return Ok(actual);
        }
        let report = self.validate_model_shapes(&txn, model, symbol_generation)?;
        if report.incompatible_tuples != 0 {
            return Err(LmdbError::ModelIncompatible {
                tuples: report.incompatible_tuples,
                samples: report.samples,
            });
        }
        let next = latest.checked_add(1).ok_or(LmdbError::RevisionExhausted)?;
        self.databases.models.put(
            &mut txn,
            model.id().as_bytes(),
            model.canonical_text().as_bytes(),
        )?;
        put_model_activation(
            &self.databases.model_activations,
            &mut txn,
            next,
            model.id(),
        )?;
        put_u64(&self.databases.metadata, &mut txn, LATEST_REVISION, next)?;
        let pruned = self.prune_if_needed(&mut txn, next)?;
        test_kill_point("activation-before-commit");
        txn.commit()?;
        test_kill_point("activation-after-commit");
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

    fn validate_model_shapes(
        &self,
        txn: &RoTxn<'_>,
        model: &AuthIr,
        generation: u64,
    ) -> Result<ActivationReport, LmdbError> {
        let mut report = ActivationReport {
            checked_shapes: 0,
            checked_tuples: 0,
            incompatible_tuples: 0,
            samples: Vec::new(),
        };
        for entry in self.databases.tuple_shapes.iter(txn)? {
            let (key, value) = entry?;
            let [resource_kind, relation, subject_kind, subject_relation] = decode_shape_key(key)?;
            let count = decode_u64(value)?;
            report.checked_shapes = report.checked_shapes.saturating_add(1);
            report.checked_tuples = report.checked_tuples.saturating_add(count);
            let resource_kind = self.resolve_symbol(txn, resource_kind, generation)?;
            let relation = self.resolve_symbol(txn, relation, generation)?;
            let subject_kind = self.resolve_symbol(txn, subject_kind, generation)?;
            let subject_relation = if subject_relation == 0 {
                None
            } else {
                Some(self.resolve_symbol(txn, subject_relation, generation)?)
            };
            let resource_name = Name::new(resource_kind.as_ref())?;
            let relation_name = Name::new(relation.as_ref())?;
            let subject_name = Name::new(subject_kind.as_ref())?;
            let subject_relation_name = subject_relation
                .as_ref()
                .map(|name| Name::new(name.as_ref()))
                .transpose()?;
            if model
                .validate_tuple_shape(
                    &resource_name,
                    &relation_name,
                    &subject_name,
                    subject_relation_name.as_ref(),
                )
                .is_err()
            {
                report.incompatible_tuples = report.incompatible_tuples.saturating_add(count);
                if report.samples.len() < 16 {
                    report.samples.push(format!(
                        "{}.{} <- {}{}",
                        resource_kind,
                        relation,
                        subject_kind,
                        subject_relation
                            .as_ref()
                            .map_or_else(String::new, |name| format!("#{name}"))
                    ));
                }
            }
        }
        Ok(report)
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
                .prune_before(
                    txn,
                    latest.saturating_sub(self.max_history_revisions - 1),
                    MAX_AUTO_PRUNE_RECORDS,
                )
                .map(|(generation, _)| Some(generation));
        }
        Ok(None)
    }

    fn prune_before(
        &self,
        txn: &mut RwTxn<'_>,
        retain_from: u64,
        max_records: usize,
    ) -> Result<(u64, u64), LmdbError> {
        let oldest = read_u64(&self.databases.metadata, txn, OLDEST_REVISION)?
            .ok_or(LmdbError::CorruptData("oldest revision is missing"))?;
        if retain_from <= oldest {
            let generation = read_u64(&self.databases.metadata, txn, SYMBOL_GENERATION)?
                .ok_or(LmdbError::CorruptData("symbol generation is missing"))?;
            return Ok((generation, oldest));
        }

        let mut expired = Vec::new();
        let mut blocked_at = None;
        for entry in self.databases.expirations.iter(txn)? {
            let (key, _) = entry?;
            let (deleted, ids, created) = decode_expiration(key)?;
            if deleted > retain_from {
                break;
            }
            if expired.len() == max_records {
                blocked_at = Some(deleted);
                break;
            }
            expired.push((key.to_vec(), ids, created));
        }
        for (expiration, ids, created) in expired {
            self.databases
                .forward
                .delete(txn, &ids.history_key(created))?;
            self.databases
                .reverse
                .delete(txn, &ids.reverse_key(created))?;
            self.databases.expirations.delete(txn, &expiration)?;
            for symbol in ids.symbols().into_iter().filter(|symbol| *symbol != 0) {
                if decrement_count(&self.databases.symbol_refs, txn, &symbol.to_be_bytes())? {
                    self.remove_symbol(txn, symbol)?;
                }
            }
        }
        let retain_from = blocked_at
            .map(|revision| revision.saturating_sub(1))
            .unwrap_or(retain_from)
            .max(oldest);
        if retain_from <= oldest {
            let generation = read_u64(&self.databases.metadata, txn, SYMBOL_GENERATION)?
                .ok_or(LmdbError::CorruptData("symbol generation is missing"))?;
            return Ok((generation, oldest));
        }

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
        let mut referenced_models = HashSet::new();
        for entry in self.databases.model_activations.iter(txn)? {
            let (_, value) = entry?;
            let bytes: [u8; 32] = value
                .try_into()
                .map_err(|_| LmdbError::CorruptData("model ID has the wrong length"))?;
            referenced_models.insert(ModelId::from_bytes(bytes));
        }
        let obsolete_models = self
            .databases
            .models
            .iter(txn)?
            .filter_map(|entry| match entry {
                Ok((key, _)) => match <[u8; 32]>::try_from(key) {
                    Ok(bytes) if !referenced_models.contains(&ModelId::from_bytes(bytes)) => {
                        Some(Ok(key.to_vec()))
                    }
                    Ok(_) => None,
                    Err(_) => Some(Err(LmdbError::CorruptData("model ID has the wrong length"))),
                },
                Err(error) => Some(Err(LmdbError::Database(error))),
            })
            .collect::<Result<Vec<_>, _>>()?;
        for key in obsolete_models {
            self.databases.models.delete(txn, &key)?;
        }
        Ok((generation, retain_from))
    }

    fn remove_symbol(&self, txn: &mut RwTxn<'_>, id: u64) -> Result<(), LmdbError> {
        let key = id.to_be_bytes();
        let text = self
            .databases
            .symbols_by_id
            .get(txn, &key)?
            .ok_or(LmdbError::CorruptData("referenced symbol is missing"))?
            .to_vec();
        self.databases.symbols_by_id.delete(txn, &key)?;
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
        increment_count(&self.databases.tuple_shapes, txn, &ids.shape_key())?;
        for symbol in ids.symbols().into_iter().filter(|symbol| *symbol != 0) {
            increment_count(&self.databases.symbol_refs, txn, &symbol.to_be_bytes())?;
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
        decrement_count(&self.databases.tuple_shapes, txn, &ids.shape_key())?;
        self.databases
            .expirations
            .put(txn, &expiration_key(revision, ids, created), b"\0")?;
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
        if committed.len() < MAX_COMMITTED_SYMBOLS_TO_CACHE {
            committed.push((text.to_owned(), id));
        }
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
        let mut by_text = self.symbols.by_text[text_shard]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if by_text.len() >= CACHE_ENTRIES_PER_SHARD && !by_text.contains_key(&text) {
            by_text.clear();
        }
        by_text.insert(text, (generation, id));
        drop(by_text);

        let mut by_id = self.symbols.by_id[id_shard]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if by_id.len() >= CACHE_ENTRIES_PER_SHARD && !by_id.contains_key(&(generation, id)) {
            by_id.clear();
        }
        by_id.insert((generation, id), value);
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
        let txn = self
            .env
            .read_txn()
            .map_err(|error| evaluation_error(LmdbError::Database(error)))?;
        let latest = read_u64(&self.databases.metadata, &txn, LATEST_REVISION)
            .map_err(evaluation_error)?
            .ok_or_else(|| EvaluationError::corrupt_store("latest revision is missing"))?;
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
        let txn = self
            .env
            .read_txn()
            .map_err(|error| evaluation_error(LmdbError::Database(error)))?;
        let symbol_generation = self.refresh_symbol_cache(&txn).map_err(evaluation_error)?;
        let oldest = read_u64(&self.databases.metadata, &txn, OLDEST_REVISION)
            .map_err(evaluation_error)?
            .ok_or_else(|| EvaluationError::corrupt_store("oldest revision is missing"))?;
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
                .ok_or_else(|| EvaluationError::corrupt_store("latest revision is missing"))?;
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
        let wildcard = EntityRef::wildcard(subject.kind().as_str())
            .map_err(|error| EvaluationError::invalid_request(error.to_string()))?;
        let mut resources = self
            .list_resources_by_subject_inner(tenant, resource_type, relations, subject, limit)
            .map_err(evaluation_error)?
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        resources.extend(
            self.list_resources_by_subject_inner(
                tenant,
                resource_type,
                relations,
                &wildcard,
                limit,
            )
            .map_err(evaluation_error)?,
        );
        Ok(Some(resources.into_iter().take(limit).collect()))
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
    fn symbols(self) -> [u64; 7] {
        [
            self.tenant,
            self.resource_kind,
            self.resource_id,
            self.relation,
            self.subject_kind,
            self.subject_id,
            self.subject_relation,
        ]
    }

    fn shape_key(self) -> [u8; 32] {
        let mut key = [0; 32];
        for (index, value) in [
            self.resource_kind,
            self.relation,
            self.subject_kind,
            self.subject_relation,
        ]
        .into_iter()
        .enumerate()
        {
            key[index * 8..(index + 1) * 8].copy_from_slice(&value.to_be_bytes());
        }
        key
    }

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

#[derive(Clone, Copy)]
struct BackupHeader {
    schema: u64,
    revision: AuthorizationRevision,
    data_len: u64,
    digest: [u8; 32],
}

fn temporary_path(parent: &Path, purpose: &str) -> PathBuf {
    let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".weave-{purpose}-{}-{sequence}",
        std::process::id()
    ))
}

fn private_file(path: &Path) -> Result<File, LmdbError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

fn set_private_permissions(path: &Path) -> Result<(), LmdbError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(0o600);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<(), LmdbError> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    Ok(())
}

fn hash_file(path: &Path) -> Result<[u8; 32], LmdbError> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(*hasher.finalize().as_bytes())
}

fn write_backup_header(file: &mut File, header: BackupHeader) -> Result<(), LmdbError> {
    file.write_all(BACKUP_MAGIC)?;
    file.write_all(&header.schema.to_be_bytes())?;
    file.write_all(header.revision.model().as_bytes())?;
    file.write_all(&header.revision.relationships().as_u64().to_be_bytes())?;
    file.write_all(&header.data_len.to_be_bytes())?;
    file.write_all(&header.digest)?;
    Ok(())
}

fn read_backup_header(file: &mut File) -> Result<BackupHeader, LmdbError> {
    let mut magic = [0_u8; 8];
    let mut schema = [0_u8; 8];
    let mut model = [0_u8; 32];
    let mut revision = [0_u8; 8];
    let mut data_len = [0_u8; 8];
    let mut digest = [0_u8; 32];
    file.read_exact(&mut magic)?;
    file.read_exact(&mut schema)?;
    file.read_exact(&mut model)?;
    file.read_exact(&mut revision)?;
    file.read_exact(&mut data_len)?;
    file.read_exact(&mut digest)?;
    if &magic != BACKUP_MAGIC {
        return Err(LmdbError::InvalidBackup("magic is invalid"));
    }
    Ok(BackupHeader {
        schema: u64::from_be_bytes(schema),
        revision: AuthorizationRevision::new(
            ModelId::from_bytes(model),
            Revision::from_u64(u64::from_be_bytes(revision)),
        ),
        data_len: u64::from_be_bytes(data_len),
        digest,
    })
}

fn extract_backup(backup: &Path, data_path: &Path) -> Result<BackupHeader, LmdbError> {
    let mut source = File::open(backup)?;
    let header = read_backup_header(&mut source)?;
    if header.schema != SCHEMA_VERSION {
        return Err(LmdbError::InvalidBackup("schema version is not supported"));
    }
    if std::fs::metadata(backup)?.len() != BACKUP_HEADER_BYTES.saturating_add(header.data_len) {
        return Err(LmdbError::InvalidBackup("length does not match the header"));
    }

    let mut target = private_file(data_path)?;
    let mut remaining = header.data_len;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; 64 * 1024];
    while remaining != 0 {
        let limit = usize::try_from(remaining.min(buffer.len() as u64))
            .map_err(|_| LmdbError::InvalidBackup("data length is unsupported"))?;
        let read = source.read(&mut buffer[..limit])?;
        if read == 0 {
            return Err(LmdbError::InvalidBackup("data is truncated"));
        }
        target.write_all(&buffer[..read])?;
        hasher.update(&buffer[..read]);
        remaining -= read as u64;
    }
    if hasher.finalize().as_bytes() != &header.digest {
        return Err(LmdbError::InvalidBackup("checksum does not match"));
    }
    target.sync_all()?;
    Ok(header)
}

fn open_environment(path: &Path, options: LmdbOptions) -> Result<Env, LmdbError> {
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

    let mut env_options = EnvOpenOptions::new();
    env_options
        .map_size(options.map_size)
        .max_dbs(16)
        .max_readers(options.max_readers);

    // SAFETY: this crate owns the environment configuration for this path and
    // never opens it with incompatible flags. Remote filesystems are unsupported.
    Ok(unsafe { env_options.open(path)? })
}

fn open_database(env: &Env, txn: &RoTxn<'_>, name: &'static str) -> Result<RawDatabase, LmdbError> {
    env.open_database(txn, Some(name))?
        .ok_or(LmdbError::CorruptData("required database is missing"))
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

fn decode_reverse_ids_history(key: &[u8]) -> Result<(TupleIds, u64), LmdbError> {
    if key.len() != 64 {
        return Err(LmdbError::CorruptData(
            "reverse history key has the wrong length",
        ));
    }
    Ok((
        TupleIds {
            tenant: decode_u64(&key[..8])?,
            resource_kind: decode_u64(&key[32..40])?,
            resource_id: decode_u64(&key[48..56])?,
            relation: decode_u64(&key[40..48])?,
            subject_kind: decode_u64(&key[8..16])?,
            subject_id: decode_u64(&key[16..24])?,
            subject_relation: decode_u64(&key[24..32])?,
        },
        decode_u64(&key[56..])?,
    ))
}

fn write_logical_chunk(
    file: &mut File,
    hasher: &mut blake3::Hasher,
    bytes: &[u8],
) -> Result<(), LmdbError> {
    file.write_all(bytes)?;
    hasher.update(bytes);
    Ok(())
}

fn write_logical_field(
    file: &mut File,
    hasher: &mut blake3::Hasher,
    bytes: &[u8],
) -> Result<(), LmdbError> {
    let length = u32::try_from(bytes.len())
        .map_err(|_| LmdbError::InvalidLogicalExport("field is too large"))?;
    write_logical_chunk(file, hasher, &length.to_be_bytes())?;
    write_logical_chunk(file, hasher, bytes)
}

fn read_logical_array<const N: usize>(
    file: &mut File,
    hasher: &mut blake3::Hasher,
) -> Result<[u8; N], LmdbError> {
    let bytes = read_exact_array(file)?;
    hasher.update(&bytes);
    Ok(bytes)
}

fn read_exact_array<const N: usize>(file: &mut File) -> Result<[u8; N], LmdbError> {
    let mut bytes = [0_u8; N];
    file.read_exact(&mut bytes)
        .map_err(|_| LmdbError::InvalidLogicalExport("file is truncated"))?;
    Ok(bytes)
}

fn read_logical_field(
    file: &mut File,
    hasher: &mut blake3::Hasher,
    maximum: usize,
) -> Result<Vec<u8>, LmdbError> {
    let length = u32::from_be_bytes(read_logical_array(file, hasher)?) as usize;
    if length > maximum {
        return Err(LmdbError::InvalidLogicalExport("field exceeds its limit"));
    }
    let mut bytes = vec![0_u8; length];
    file.read_exact(&mut bytes)
        .map_err(|_| LmdbError::InvalidLogicalExport("field is truncated"))?;
    hasher.update(&bytes);
    Ok(bytes)
}

fn logical_text(bytes: Vec<u8>) -> Result<String, LmdbError> {
    String::from_utf8(bytes).map_err(|_| LmdbError::InvalidLogicalExport("field is not UTF-8"))
}

fn parse_entity_ref(value: String) -> Result<EntityRef, LmdbError> {
    let (kind, remainder) = value
        .split_once(':')
        .ok_or(LmdbError::InvalidLogicalExport(
            "entity reference does not contain `:`",
        ))?;
    match remainder.split_once('#') {
        Some((id, relation)) => Ok(EntityRef::subject_set(kind, id, relation)?),
        None => Ok(EntityRef::new(kind, remainder)?),
    }
}

fn record_finding(report: &mut IntegrityReport, finding: impl Into<String>) {
    report.healthy = false;
    if report.findings.len() < 100 {
        report.findings.push(finding.into());
    } else {
        report.findings_truncated = true;
    }
}

fn io_error_kind(error: &std::io::Error) -> LmdbErrorKind {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        LmdbErrorKind::Permission
    } else if matches!(error.raw_os_error(), Some(28 | 112)) {
        LmdbErrorKind::Capacity
    } else {
        LmdbErrorKind::Io
    }
}

#[cfg(debug_assertions)]
fn test_kill_point(name: &str) {
    if std::env::var("WEAVE_TEST_KILL_POINT").as_deref() == Ok(name) {
        std::process::abort();
    }
}

#[cfg(not(debug_assertions))]
const fn test_kill_point(_name: &str) {}

fn read_u64<K: AsRef<[u8]>>(
    database: &RawDatabase,
    txn: &RoTxn<'_>,
    key: K,
) -> Result<Option<u64>, LmdbError> {
    database.get(txn, key.as_ref())?.map(decode_u64).transpose()
}

fn increment_count(
    database: &RawDatabase,
    txn: &mut RwTxn<'_>,
    key: &[u8],
) -> Result<(), LmdbError> {
    let count = read_u64(database, txn, key)?
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(LmdbError::CorruptData("reference count overflowed"))?;
    put_u64(database, txn, key, count)
}

fn decrement_count(
    database: &RawDatabase,
    txn: &mut RwTxn<'_>,
    key: &[u8],
) -> Result<bool, LmdbError> {
    let count = read_u64(database, txn, key)?
        .ok_or(LmdbError::CorruptData("reference count is missing"))?;
    if count == 1 {
        database.delete(txn, key)?;
        Ok(true)
    } else {
        put_u64(database, txn, key, count - 1)?;
        Ok(false)
    }
}

fn expiration_key(deleted: u64, ids: TupleIds, created: u64) -> Vec<u8> {
    let mut key = Vec::with_capacity(72);
    key.extend_from_slice(&deleted.to_be_bytes());
    key.extend_from_slice(&ids.live_key());
    key.extend_from_slice(&created.to_be_bytes());
    key
}

fn decode_shape_key(key: &[u8]) -> Result<[u64; 4], LmdbError> {
    if key.len() != 32 {
        return Err(LmdbError::CorruptData(
            "tuple shape key has the wrong length",
        ));
    }
    Ok([
        decode_u64(&key[..8])?,
        decode_u64(&key[8..16])?,
        decode_u64(&key[16..24])?,
        decode_u64(&key[24..])?,
    ])
}

fn decode_expiration(key: &[u8]) -> Result<(u64, TupleIds, u64), LmdbError> {
    if key.len() != 72 {
        return Err(LmdbError::CorruptData(
            "expiration key has the wrong length",
        ));
    }
    Ok((
        decode_u64(&key[..8])?,
        decode_live_tuple(&key[8..64])?,
        decode_u64(&key[64..])?,
    ))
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

fn evaluation_error(error: LmdbError) -> EvaluationError {
    let message = format!("LMDB relationship store failed: {error}");
    match error.kind() {
        LmdbErrorKind::Invalid => EvaluationError::invalid_request(message),
        LmdbErrorKind::Capacity => EvaluationError::storage_capacity(message),
        LmdbErrorKind::Readers => EvaluationError::readers_exhausted(message),
        LmdbErrorKind::ReopenRequired => EvaluationError::reopen_required(message),
        LmdbErrorKind::Corruption => EvaluationError::corrupt_store(message),
        LmdbErrorKind::Incompatible => EvaluationError::incompatible_store(message),
        LmdbErrorKind::Permission => EvaluationError::permission_denied(message),
        LmdbErrorKind::Conflict | LmdbErrorKind::Io | LmdbErrorKind::Model => {
            EvaluationError::store_unavailable(message)
        }
    }
}

fn symbol_text_shard(text: &str) -> usize {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish() as usize & (CACHE_SHARDS - 1)
}

const fn symbol_id_shard(id: u64) -> usize {
    id as usize & (CACHE_SHARDS - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const MODEL: &str = r#"
schema v1
model migration_fixture
type user
type document {
  relation viewer: user
  permission view = viewer
}
"#;

    #[test]
    fn inspection_is_read_only_and_schema_two_migration_is_explicit() -> Result<(), Box<dyn Error>>
    {
        let directory = TempDir::new()?;
        let model = compile_model(MODEL)?;
        let store = LmdbStore::open(directory.path(), &model)?;
        let tuple = RelationshipTuple::new(
            TenantId::new("acme")?,
            EntityRef::new("document", "report")?,
            "viewer",
            EntityRef::new("user", "alice")?,
        )?;
        store.write(&model, &[Mutation::Touch(tuple)])?;
        drop(store);

        let options = LmdbOptions::new();
        let env = open_environment(directory.path(), options)?;
        let databases = LmdbStore::open_databases(&env)?;
        let mut txn = env.write_txn()?;
        databases.models.clear(&mut txn)?;
        databases.symbol_refs.clear(&mut txn)?;
        databases.tuple_shapes.clear(&mut txn)?;
        databases.expirations.clear(&mut txn)?;
        put_u64(&databases.metadata, &mut txn, VERSION, 2)?;
        txn.commit()?;
        drop(env);

        let before = std::fs::metadata(directory.path().join("data.mdb"))?.modified()?;
        let inspection = LmdbStore::inspect(directory.path(), options)?;
        assert_eq!(inspection.schema_version, 2);
        assert_eq!(
            LmdbStore::plan_migration(directory.path(), options)?.from,
            2
        );
        assert!(matches!(
            LmdbStore::open(directory.path(), &model),
            Err(LmdbError::IncompatibleSchema(2))
        ));
        assert_eq!(
            std::fs::metadata(directory.path().join("data.mdb"))?.modified()?,
            before
        );

        let migrated = LmdbStore::migrate(directory.path(), &model, options)?;
        assert_eq!(migrated.stats()?.schema_version, SCHEMA_VERSION);
        assert!(migrated.verify_integrity(true)?.healthy);
        Ok(())
    }

    #[test]
    fn full_integrity_check_detects_cross_index_corruption() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let model = compile_model(MODEL)?;
        let store = LmdbStore::open(directory.path(), &model)?;
        store.write(
            &model,
            &[Mutation::Touch(RelationshipTuple::new(
                TenantId::new("acme")?,
                EntityRef::new("document", "report")?,
                "viewer",
                EntityRef::new("user", "alice")?,
            )?)],
        )?;

        let mut txn = store.env.write_txn()?;
        let (key, created) = store
            .databases
            .live_tuples
            .iter(&txn)?
            .next()
            .transpose()?
            .ok_or("live tuple is missing")?;
        let ids = decode_live_tuple(key)?;
        let created = decode_u64(created)?;
        store
            .databases
            .reverse
            .delete(&mut txn, &ids.reverse_key(created))?;
        txn.commit()?;

        let report = store.verify_integrity(true)?;
        assert!(!report.healthy);
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.contains("matching reverse"))
        );
        Ok(())
    }

    #[test]
    fn symbol_cache_stays_bounded_under_high_cardinality() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let model = compile_model(MODEL)?;
        let store = LmdbStore::open(directory.path(), &model)?;
        let symbols = CACHE_SHARDS * CACHE_ENTRIES_PER_SHARD * 2;
        for id in 0..symbols {
            store.cache_symbol(format!("resource-{id}"), id as u64, 0);
        }
        assert!(store.symbols.by_text.iter().all(|shard| {
            shard
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
                <= CACHE_ENTRIES_PER_SHARD
        }));
        assert!(store.symbols.by_id.iter().all(|shard| {
            shard
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
                <= CACHE_ENTRIES_PER_SHARD
        }));
        assert_eq!(
            store.cached_id(&format!("resource-{}", symbols - 1), 0),
            Some((symbols - 1) as u64)
        );
        Ok(())
    }
}
