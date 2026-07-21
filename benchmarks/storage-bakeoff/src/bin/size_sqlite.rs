fn main() -> rusqlite::Result<()> {
    let connection = rusqlite::Connection::open_in_memory()?;
    connection.execute_batch("CREATE TABLE probe(k BLOB PRIMARY KEY, v BLOB) WITHOUT ROWID;")?;
    println!("{}", rusqlite::version());
    Ok(())
}
