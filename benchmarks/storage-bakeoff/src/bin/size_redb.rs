use redb::{Database, TableDefinition};

const PROBE: TableDefinition<&str, u64> = TableDefinition::new("probe");

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("weave-redb-size-{}", std::process::id()));
    let database = Database::create(&path)?;
    let transaction = database.begin_write()?;
    transaction.open_table(PROBE)?.insert("probe", 1)?;
    transaction.commit()?;
    drop(database);
    std::fs::remove_file(path)?;
    println!("redb");
    Ok(())
}
