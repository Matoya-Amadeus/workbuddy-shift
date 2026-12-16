use super::workspace_names::{uri_to_local_path, workspace_label, workspace_names_from_storage};

fn temp_storage(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "wb_shift_ws_names_{}_{}",
        uuid::Uuid::new_v4().simple(),
        name
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_workspace(storage: &Path, id: &str, body: &str) {
    let dir = storage.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("workspace.json"), body).unwrap();
}

/// `md5("F:\\myWorkspace\\JavBoss")`（独立算好后硬编码，避免用例与实现共用同一算法）。
const JAVBOSS_HASH: &str = "6d54b9be2c413bcda90bdc84e33bb03b";
const WORKSPACE_FILE_HASH: &str = "6266472c50f6ce51c02860882c83f7a5";

#[test]
fn uri_to_local_path_restores_windows_and_posix_paths() {
    assert_eq!(
        uri_to_local_path("file:///F%3A/myWorkspace/JavBoss").as_deref(),
        Some("F:\\myWorkspace\\JavBoss")
    );
    assert_eq!(
        uri_to_local_path("file:///F%3A/my%20dir/%E4%B8%AD%E6%96%87").as_deref(),
        Some("F:\\my dir\\中文")
    );
    assert_eq!(
        uri_to_local_path("file:///Users/me/notes").as_deref(),
        Some("/Users/me/notes")
    );
    assert_eq!(uri_to_local_path("vscode-remote://ssh-remote/x"), None);
    assert_eq!(uri_to_local_path(""), None);
}

#[test]
fn workspace_label_uses_last_segment_and_strips_workspace_suffix() {
    assert_eq!(workspace_label("F:\\myWorkspace\\JavBoss").as_deref(), Some("JavBoss"));
    assert_eq!(
        workspace_label("D:\\Projects\\demo.code-workspace").as_deref(),
        Some("demo")
    );
    assert_eq!(
        workspace_label("/Users/me/notes/").as_deref(),
        Some("notes")
    );
    assert_eq!(workspace_label(""), None);
    assert_eq!(workspace_label("C:\\"), None);
    assert_eq!(workspace_label("D:"), None);
}

#[test]
fn workspace_names_from_storage_maps_folder_and_workspace_file_hashes() {
    let storage = temp_storage("basic");
    write_workspace(
        &storage,
        "ignored-by-folder-id",
        r#"{"folder":"file:///F%3A/myWorkspace/JavBoss"}"#,
    );
    write_workspace(
        &storage,
        "ignored-by-folder-id-2",
        r#"{"workspace":"file:///D%3A/Projects/demo.code-workspace"}"#,
    );
    // 损坏与缺字段的条目直接跳过，不影响其它工作区。
    write_workspace(&storage, "broken", "not-json");
    write_workspace(&storage, "empty", "{}");
    write_workspace(&storage, "remote", r#"{"folder":"vscode-remote://host/x"}"#);

    let names = workspace_names_from_storage(&storage);
    assert_eq!(names.get(JAVBOSS_HASH).map(String::as_str), Some("JavBoss"));
    assert_eq!(
        names.get(WORKSPACE_FILE_HASH).map(String::as_str),
        Some("demo")
    );
    // 每条工作区按「原样 / 小写 / 正斜杠」三种路径口径各登记一份，因此是 2 条 × 3 个键；
    // 关键是两个真实路径哈希都命中，且损坏 / 缺字段 / 远程 URI 没有贡献条目。
    assert_eq!(names.len(), 6);
    let _ = std::fs::remove_dir_all(&storage);
}
