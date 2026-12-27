// 插件 5.x 会话库与旧目录树的幽灵治理对齐测试（#149/#153 口径）。

const PDB_UNMIGRATED_LEGACY: &str = "cccccccccccccccccccccccccccccccc";

#[test]
fn plugin_db_gone_row_marks_legacy_session_gone_in_scan() {
    let fixture = Fixture::new("plugin-db-gone-scan");
    // 旧目录树里既有「已被 5.x 库标为已删除」的会话，也有完全没有 DB 行的未迁移会话。
    pdb_seed_legacy_messages(
        &fixture,
        PDB_SRC_UID,
        PDB_CBC_HEX,
        "已被 5.x 删除的旧会话",
        &["old-deleted"],
    );
    pdb_seed_legacy_messages(
        &fixture,
        PDB_SRC_UID,
        PDB_UNMIGRATED_LEGACY,
        "未迁移的旧会话",
        &["old-unmigrated"],
    );
    let db = pdb_create_db(&fixture, PDB_SRC_UID);
    pdb_insert_row(&db, PDB_CBC_HEX, PDB_SRC_UID, "已删除", 5000, "cbc");
    Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE conversations SET deleted_at = 1 WHERE id = ?1",
            rusqlite::params![PDB_CBC_HEX],
        )
        .unwrap();

    let scan = conversation_index_scan_with_projects(VSCODE_STORE, &fixture.root, PDB_SRC_UID, None);
    assert!(
        !scan.locators.contains_key(PDB_CBC_HEX),
        "DB 行级 Gone 必须压掉旧目录定位"
    );
    assert!(scan.db_ghosts.contains(PDB_CBC_HEX));
    assert!(!scan.holds(PDB_CBC_HEX), "已删行不得靠旧目录目录证据复活");
    assert!(scan.locators.contains_key(PDB_UNMIGRATED_LEGACY));
    assert!(scan.holds(PDB_UNMIGRATED_LEGACY), "查无 DB 行的旧会话必须保留");
}
