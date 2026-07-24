#![no_main]

use std::fs;

use libfuzzer_sys::fuzz_target;
use weave_lmdb::{LmdbOptions, LmdbStore};

fuzz_target!(|data: &[u8]| {
    let digest = blake3::hash(data).to_hex().to_string();
    let root = std::env::temp_dir().join(format!("weave-fuzz-{}", &digest[..16]));
    let source = root.with_extension("logical");
    let target = root.with_extension("store");
    if fs::write(&source, data).is_ok() {
        let _ = LmdbStore::import_logical(&source, &target, LmdbOptions::new().map_size(16 << 20));
    }
    let _ = fs::remove_file(source);
    let _ = fs::remove_dir_all(target);
});
