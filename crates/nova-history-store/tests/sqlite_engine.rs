#[test]
fn bundled_engine_includes_wal_reset_fix() {
    let root = tempfile::tempdir().unwrap();
    let db = nova_history_store::initialize(root.path()).unwrap();
    let (version, source_id): (String, String) = db
        .query_row("SELECT sqlite_version(), sqlite_source_id()", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert!(
        rusqlite::version_number() >= 3_051_003,
        "bundled SQLite lacks the WAL-reset fix: {version} ({source_id})"
    );
}
