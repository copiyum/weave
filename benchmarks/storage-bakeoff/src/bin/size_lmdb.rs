use heed::EnvOpenOptions;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("weave-lmdb-size-{}", std::process::id()));
    std::fs::create_dir_all(&path)?;
    let environment = unsafe { EnvOpenOptions::new().map_size(1 << 20).open(&path)? };
    environment.force_sync()?;
    environment.prepare_for_closing().wait();
    std::fs::remove_dir_all(path)?;
    println!("lmdb");
    Ok(())
}
