//! 存储管理的行为测试：全部在临时沙箱里造数，不读写真实账号 / 客户端数据。

use super::catalog::{self, CLIPBOARD_RETENTION_DAYS};
use super::clean::clean;
use super::sessions::{scan_sessions_with_links, Bundle};
use super::trash;
use crate::modules::variant::WbVariant;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::path::Path;

mod backup_reuse;
mod bench;
mod fixture;
mod payload_fingerprint;
mod redundant;
mod reveal;
mod row_guard;
mod scan_bench;
mod session_paths;
mod snapshot;
mod soft_deleted;

use fixture::{lock_snapshot, Sandbox};

/// 夹具入口：显式给数据根 / 关联主表根 / 行集合（不碰真实客户端数据）。
///
/// 原本是 `sessions.rs` 里一段 `#[cfg(test)]` 的转发函数；移到测试侧后
/// `sessions.rs` 回到 500 行以内（`scripts/check-structure.mjs` 的门槛）。
fn scan_sessions_at(
    variant: WbVariant,
    data_root: &Path,
    store_root: &Path,
    rows: Vec<Map<String, Value>>,
) -> Vec<Bundle> {
    scan_sessions_with_links(
        variant,
        data_root,
        store_root,
        rows,
        &super::sessions::read_session_links(store_root),
    )
}

fn mtime(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .map(|time| {
            time.duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

#[test]
fn dry_run_writes_nothing_and_creates_no_trash() {
    let _guard = lock_snapshot();
    let sandbox = Sandbox::new("dry-run");
    let log = sandbox.data_root.join("logs/app.log");
    std::fs::create_dir_all(log.parent().expect("父目录")).expect("建日志目录");
    std::fs::write(&log, b"log").expect("写日志");
    let before = mtime(&log);

    let plan = sandbox
        .session_clean(
            json!([{ "kind": "category", "id": "client.cn.logs" }]),
            true,
        )
        .expect("dry-run 应成功");
    assert_eq!(plan["dryRun"], true);
    assert_eq!(plan["items"].as_array().map(|items| items.len()), Some(1));
    assert!(log.exists(), "dry-run 不得移动文件");
    assert_eq!(mtime(&log), before, "dry-run 不得改变 mtime");
    assert!(
        !sandbox.roots.trash_root().exists(),
        "dry-run 不得创建回收站"
    );
}

#[test]
fn category_clean_goes_to_trash_and_restores() {
    let _guard = lock_snapshot();
    let sandbox = Sandbox::new("category-roundtrip");
    let log = sandbox.data_root.join("logs/app.log");
    std::fs::create_dir_all(log.parent().expect("父目录")).expect("建日志目录");
    std::fs::write(&log, b"log").expect("写日志");

    let result = sandbox
        .session_clean(
            json!([{ "kind": "category", "id": "client.cn.logs" }]),
            false,
        )
        .expect("清理成功");
    assert_eq!(result["moved"], 1);
    assert!(!log.exists(), "源目录应已移走");
    let id = result["trashId"].as_str().expect("回收站 id").to_string();

    let restored = trash::restore_entry(&sandbox.roots, &id).expect("恢复成功");
    assert_eq!(restored["restoredFiles"], 1);
    assert!(log.exists(), "目录必须回到原路径");
}

#[test]
fn single_entry_removal_marks_partial_and_keeps_row() {
    let _guard = lock_snapshot();
    let sandbox = Sandbox::new("single-entry");
    sandbox.make_db(&[("s1", None)]);
    sandbox.write_session_assets("s1");

    let result = sandbox
        .session_clean(
            json!([{ "kind": "session", "id": "s1", "entries": ["file-history"] }]),
            false,
        )
        .expect("删单文件成功");
    assert_eq!(result["deletedRows"], 0);

    let payload = super::sessions_payload(&sandbox.roots, WbVariant::Cn, &sandbox.data_root);
    let bundle = payload["sessions"]
        .as_array()
        .expect("会话数组")
        .iter()
        .find(|item| item["id"] == "s1")
        .expect("找到会话");
    assert_eq!(bundle["presence"], "partial");
    assert_eq!(bundle["rowStatus"], "live");
}

#[test]
fn body_removal_marks_body_missing_without_deleting_row() {
    let _guard = lock_snapshot();
    let sandbox = Sandbox::new("body-missing");
    sandbox.make_db(&[("s1", None)]);
    sandbox.write_session_assets("s1");

    sandbox
        .session_clean(
            json!([{ "kind": "session", "id": "s1", "entries": ["body"] }]),
            false,
        )
        .expect("删正文成功");

    let payload = super::sessions_payload(&sandbox.roots, WbVariant::Cn, &sandbox.data_root);
    let bundle = payload["sessions"]
        .as_array()
        .expect("会话数组")
        .iter()
        .find(|item| item["id"] == "s1")
        .expect("找到会话");
    assert_eq!(bundle["presence"], "bodyMissing");

    let conn = Connection::open(sandbox.data_root.join("workbuddy.db")).expect("开库");
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions WHERE id='s1'", [], |row| {
            row.get(0)
        })
        .expect("查行");
    assert_eq!(rows, 1, "删正文不得删行");
}

#[test]
fn live_session_delete_backs_up_db_and_restores_row_and_files() {
    let _guard = lock_snapshot();
    let sandbox = Sandbox::new("live-roundtrip");
    sandbox.make_db(&[("s1", None), ("s2", None)]);
    sandbox.write_session_assets("s1");

    let result = sandbox
        .session_clean(
            json!([{ "kind": "session", "id": "s1", "deleteRow": true }]),
            false,
        )
        .expect("删会话成功");
    assert_eq!(result["deletedRows"], 1);
    let warnings = result["warnings"].as_array().cloned().unwrap_or_default();
    assert!(
        warnings
            .iter()
            .any(|item| item.as_str().unwrap_or_default().contains("云端")),
        "必须提示云端可能拉回：{warnings:?}"
    );

    let conn = Connection::open(sandbox.data_root.join("workbuddy.db")).expect("开库");
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions WHERE id='s1'", [], |row| {
            row.get(0)
        })
        .expect("查行");
    assert_eq!(rows, 0, "行应已删除");

    let id = result["trashId"].as_str().expect("回收站 id").to_string();
    let backup = sandbox.roots.storage_backup_root().join(&id).join("cn.db");
    assert!(backup.is_file(), "删行前必须有整库备份");

    let restored = trash::restore_entry(&sandbox.roots, &id).expect("恢复成功");
    assert_eq!(restored["restoredRows"], 1);
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions WHERE id='s1'", [], |row| {
            row.get(0)
        })
        .expect("查行");
    assert_eq!(rows, 1, "行必须恢复");
    assert!(
        sandbox.data_root.join("projects/ws/s1.jsonl").exists(),
        "正文必须恢复"
    );
}

#[test]
fn protected_categories_and_running_client_are_rejected_before_writing() {
    let _guard = lock_snapshot();
    let sandbox = Sandbox::new("reject");
    sandbox.make_db(&[("s1", None)]);
    sandbox.write_session_assets("s1");

    let error = sandbox
        .session_clean(
            json!([{ "kind": "category", "id": "client.cn.binaries" }]),
            false,
        )
        .expect_err("受保护分类必须拒绝");
    assert!(error.contains("运行时"), "{error}");

    let mut ctx = sandbox.ctx();
    ctx.client_running = true;
    let error = clean(
        &ctx,
        false,
        &json!([{ "kind": "session", "id": "s1", "deleteRow": true }]),
    )
    .expect_err("客户端运行中必须拒绝");
    assert!(error.contains("退出"), "{error}");
    assert!(
        sandbox.data_root.join("projects/ws/s1.jsonl").exists(),
        "被拒绝时不得写入"
    );
    assert!(
        !sandbox.roots.trash_root().exists(),
        "被拒绝时不得创建回收站"
    );
}

#[test]
fn clipboard_category_only_selects_files_older_than_retention() {
    let sandbox = Sandbox::new("clipboard");
    let dir = sandbox.data_root.join("clipboard-images");
    std::fs::create_dir_all(&dir).expect("建目录");
    let old = dir.join("old.png");
    let fresh = dir.join("fresh.png");
    std::fs::write(&old, b"old").expect("写旧文件");
    std::fs::write(&fresh, b"fresh").expect("写新文件");

    let cutoff = std::time::SystemTime::now()
        - std::time::Duration::from_secs((CLIPBOARD_RETENTION_DAYS + 5) * 24 * 3600);
    set_mtime(&old, cutoff);

    let catalog = catalog::catalog(&sandbox.roots, WbVariant::Cn, "");
    let category =
        catalog::find(&catalog.categories, "client.cn.clipboard-images").expect("剪贴板分类");
    assert_eq!(category.units.len(), 1, "只应选中 30 天前的文件");
    assert!(category.units[0].path.ends_with("old.png"));
}

fn set_mtime(path: &Path, time: std::time::SystemTime) {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("打开文件");
    file.set_modified(time).expect("设置 mtime");
}

/// 登录页准备/切号留下的登录态备份进入「登录态备份」可清理分类（不落进只读 other）；
/// 说明文案写清「成功即删、失败保留供回滚」的保留策略。
#[test]
fn login_backups_are_listed_as_deletable_category() {
    let sandbox = Sandbox::new("login-backups");
    let backups = sandbox.base.join(".workbuddy-shift").join("backups");
    std::fs::create_dir_all(&backups).expect("建备份目录");
    std::fs::write(
        backups.join("workbuddy-login-1-workbuddy-desktop.info"),
        b"{}",
    )
    .expect("写 WorkBuddy 登录页准备备份");
    std::fs::write(backups.join("ide-login-cn-1-state.vscdb"), b"db")
        .expect("写 IDE 登录页准备备份");
    std::fs::write(backups.join("vscode-ext-login-1-state.vscdb"), b"db")
        .expect("写 VS Code 插件登录页准备备份");
    std::fs::write(
        backups.join("vscode-ext-login-1-Tencent-Cloud.coding-copilot@vscode.info"),
        b"{}",
    )
    .expect("写 VS Code 插件宿主登录态备份");
    std::fs::write(backups.join("unrelated.txt"), b"x").expect("写无关文件");

    let catalog = catalog::catalog(&sandbox.roots, WbVariant::Cn, "");
    let category =
        catalog::find(&catalog.categories, "tool.login-backups").expect("登录态备份分类");
    assert!(category.deletable, "登录态备份应可清理");
    assert_eq!(category.units.len(), 4, "只列登录态备份文件");
    let names: Vec<_> = category
        .units
        .iter()
        .filter_map(|unit| unit.path.file_name().and_then(|n| n.to_str()))
        .collect();
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("vscode-ext-login-") && n.ends_with("state.vscdb")),
        "VS Code 插件 state.vscdb 备份必须可清理"
    );
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("vscode-ext-login-") && n.ends_with(".info")),
        "VS Code 插件宿主 .info 备份必须可清理"
    );
    assert!(category.note.contains("成功后即删"), "说明保留策略");
}

#[test]
fn whitelist_rejects_outside_paths() {
    let sandbox = Sandbox::new("whitelist");
    let outside = sandbox.base.join("outside.txt");
    std::fs::write(&outside, b"x").expect("写外部文件");
    assert!(
        sandbox.roots.root_containing(&outside).is_none(),
        "白名单外路径不得解析到根"
    );
    let target = sandbox.data_root.join("logs/app.log");
    assert!(
        sandbox.roots.root_containing(&target).is_some(),
        "白名单内路径必须解析到根"
    );
    let error = super::reveal(&sandbox.roots, &outside.to_string_lossy(), "select", None)
        .expect_err("白名单外必须拒绝");
    assert!(error.contains("白名单"), "{error}");
}

#[test]
fn revalidate_reports_missing_body_after_external_delete() {
    let _guard = lock_snapshot();
    let sandbox = Sandbox::new("revalidate");
    sandbox.make_db(&[("s1", None)]);
    sandbox.write_session_assets("s1");

    let before = super::revalidate(
        &sandbox.roots,
        WbVariant::Cn,
        &sandbox.data_root,
        &json!(["session:s1"]),
    )
    .expect("校验成功");
    assert_eq!(before["items"][0]["presence"], "present");

    std::fs::remove_file(sandbox.data_root.join("projects/ws/s1.jsonl")).expect("模拟外部删除");
    let after = super::revalidate(
        &sandbox.roots,
        WbVariant::Cn,
        &sandbox.data_root,
        &json!(["session:s1"]),
    )
    .expect("校验成功");
    assert_eq!(after["items"][0]["presence"], "bodyMissing");
}

// 定位 scope 的用例在 `tests/reveal.rs`：默认只在白名单内打开，`cwd` 放开只读定位但
// 拒绝 UNC / 设备 / 相对路径 / `..` 穿越（只测纯函数，不真的启动 explorer）。

/// 会话资产包分类口径（从 `sessions.rs` 拆出，避免单文件超过 500 行）。
mod session_assets {
    use super::scan_sessions_at;
    use crate::modules::variant::WbVariant;
    use serde_json::{json, Map, Value};
    use std::path::PathBuf;

    fn temp_root(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wb-storage-sessions-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建夹具目录");
        dir
    }

    fn row(id: &str, deleted: Option<i64>) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("id".into(), json!(id));
        map.insert("user_id".into(), json!("u1"));
        map.insert("cwd".into(), json!("D:/workbuddy-shift"));
        map.insert("title".into(), json!(format!("标题 {id}")));
        map.insert("updated_at".into(), json!(100));
        map.insert("is_playground".into(), json!(0));
        map.insert(
            "deleted_at".into(),
            deleted.map(|v| json!(v)).unwrap_or(Value::Null),
        );
        map
    }

    #[test]
    fn presence_reflects_missing_body_and_sidecar() {
        let root = temp_root("presence");
        std::fs::create_dir_all(root.join("projects/ws")).expect("建目录");
        std::fs::write(root.join("projects/ws/s1.jsonl"), b"{}").expect("写正文");
        std::fs::create_dir_all(root.join("projects/ws/s1/subagents")).expect("建附属目录");
        std::fs::create_dir_all(root.join("artifact-index")).expect("建索引目录");
        std::fs::write(root.join("artifact-index/s1.json"), b"{}").expect("写索引");

        let bundles = scan_sessions_at(WbVariant::Cn, &root, &root, vec![row("s1", None)]);
        let bundle = bundles.iter().find(|b| b.id == "s1").expect("找到会话");
        assert_eq!(bundle.row_status, "live");
        assert_eq!(
            bundle.presence, "partial",
            "缺 file-history / changes 应为 partial"
        );
        assert!(bundle.has_body());

        let bundles = scan_sessions_at(WbVariant::Cn, &root, &root, vec![row("s2", None)]);
        let bundle = bundles.iter().find(|b| b.id == "s2").expect("找到会话");
        assert_eq!(bundle.presence, "bodyMissing");
        assert_eq!(bundle.row_status, "live");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn soft_deleted_and_orphan_are_distinguished() {
        let root = temp_root("orphan");
        std::fs::create_dir_all(root.join("projects/ws")).expect("建目录");
        std::fs::write(root.join("projects/ws/dead.jsonl"), b"{}").expect("写正文");
        std::fs::write(root.join("projects/ws/orphan.jsonl"), b"{}").expect("写正文");

        let bundles = scan_sessions_at(WbVariant::Cn, &root, &root, vec![row("dead", Some(1234))]);
        let dead = bundles.iter().find(|b| b.id == "dead").expect("软删除行");
        assert_eq!(dead.row_status, "softDeleted");
        let orphan = bundles.iter().find(|b| b.id == "orphan").expect("孤儿");
        assert_eq!(orphan.row_status, "none");
        assert_eq!(orphan.presence, "orphan");
        let _ = std::fs::remove_dir_all(&root);
    }
}
