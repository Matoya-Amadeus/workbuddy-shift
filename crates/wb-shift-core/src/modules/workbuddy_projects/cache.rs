//! 从 WorkBuddy 客户端缓存读取「项目 id → 名称」。
//!
//! 关联会话主列表的「项目」标签需要原生项目名，但本地 `workbuddy.db` 没有 projects 表：
//! 项目名只存在于客户端前端缓存
//! `storage/user-<uid>[-personal]/scoped/<hash>/conversation-list.json`。
//! WorkBuddy 5.14.1+（项目与频道合并）改读 `projectlist:v2` / `projectlist:all:v2`，
//! 旧版客户端写 `projectlist:v1`；这里按 v2 优先、v1 兜底读取。
//! 只读该缓存，不联网、不写盘；缓存缺失 / 损坏时返回空表，调用方回退到
//! `spaces.name` / `cwd` 的旧口径。
//!
//! 结果带 30s TTL：项目新建或改名后，主列表最迟在下次刷新（或 30s 后）可见；
//! 避免同一轮列表构建里每个成员都重新解析一遍 JSON。缓存可重建，锁中毒时直接跳过缓存读盘，
//! 不把锁错误传给列表。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(30);

type Cache = HashMap<PathBuf, (Instant, HashMap<String, String>)>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 读取某账号（`uid`）在 `data_root` 下的项目名映射。
///
/// `data_root` 是 WorkBuddy 数据根（生产为 `~/.workbuddy`，用例注入临时目录）；
/// 只扫描该账号自己的 `user-<uid>` / `user-<uid>-personal` 目录，避免串到其他账号。
pub(crate) fn names(data_root: &Path, uid: &str) -> HashMap<String, String> {
    let uid = uid.trim();
    if data_root.as_os_str().is_empty() || uid.is_empty() {
        return HashMap::new();
    }
    let key = data_root.join(uid);
    if let Ok(guard) = cache().lock() {
        if let Some((at, names)) = guard.get(&key) {
            if at.elapsed() < TTL {
                return names.clone();
            }
        }
    }

    let mut names = read_names(data_root, uid);
    // 项目同步刚创建的目标项目还没进客户端缓存（客户端不刷新就没有 `projectlist:v1`）；
    // 用本工具的 `workbuddy-projects/state.json` 补一层：它记录了已建立关联的两侧项目名，
    // 只补缺，不覆盖客户端缓存的更新值。
    for (id, name) in local_names() {
        names.entry(id).or_insert(name);
    }
    if let Ok(mut guard) = cache().lock() {
        guard.insert(key, (Instant::now(), names.clone()));
    }
    names
}

/// 从本工具的项目关联状态里读「项目 id → 名称」，用于客户端缓存还没刷新时兜底。
///
/// `links::load()` 在文件不存在时返回空 `State`；损坏时返回错误，这里一律当没有兜底，
/// 不影响主列表原有的 `spaceName` / `cwd` 口径。
fn local_names() -> HashMap<String, String> {
    let Ok(state) = super::links::load() else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for link in state.links {
        out.entry(link.left.project_id)
            .or_insert(link.left_base.name);
        out.entry(link.right.project_id)
            .or_insert(link.right_base.name);
    }
    out
}

fn read_names(data_root: &Path, uid: &str) -> HashMap<String, String> {
    // 客户端同时存在 `user-<uid>` 与 `user-<uid>-personal` 两种目录；项目缓存只落在其中一处，
    // 两个都扫，后读到的同名 id 不覆盖先读到的非空名称。
    let mut docs = Vec::new();
    for dir in [format!("user-{uid}-personal"), format!("user-{uid}")] {
        let scoped = data_root.join("storage").join(dir).join("scoped");
        let Ok(entries) = std::fs::read_dir(&scoped) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path().join("conversation-list.json");
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            docs.push(value);
        }
    }
    let mut out = HashMap::new();
    // 5.14.1+ 的客户端把项目缓存键改成 v2（`projectlist:all:v2` 是「全部」视图）；
    // 旧版客户端仍只写 `projectlist:v1`。键的顺序即优先级：v2 视图 → v2 全部 → v1。
    // 新旧键并存时同一个项目取先读到的非空名称（新键覆盖旧名），旧键仅补缺。
    for key in ["projectlist:v2", "projectlist:all:v2", "projectlist:v1"] {
        for value in &docs {
            let Some(items) = value.get(key).and_then(serde_json::Value::as_array) else {
                continue;
            };
            for item in items {
                let Some(id) = item
                    .get("projectId")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                else {
                    continue;
                };
                let Some(name) = item
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                else {
                    continue;
                };
                out.entry(id.to_string())
                    .or_insert_with(|| name.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_root(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "wbs-project-cache-{tag}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("临时目录");
        root
    }

    fn write_cache(root: &Path, dir: &str, hash: &str, body: &str) {
        let scoped = root.join("storage").join(dir).join("scoped").join(hash);
        fs::create_dir_all(&scoped).expect("scoped 目录");
        fs::write(scoped.join("conversation-list.json"), body).expect("缓存文件");
    }

    #[test]
    fn reads_projectlist_from_personal_and_plain_dirs() {
        let root = temp_root("merge");
        write_cache(
            &root,
            "user-u1-personal",
            "a",
            r#"{"projectlist:v1":[{"projectId":"p1","name":"测试"},{"projectId":"p2","name":"  "}]}"#,
        );
        write_cache(
            &root,
            "user-u1",
            "b",
            r#"{"projectlist:v1":[{"projectId":"p2","name":"另一个"},{"projectId":"","name":"空 id"}]}"#,
        );

        let names = read_names(&root, "u1");
        assert_eq!(names.get("p1").map(String::as_str), Some("测试"));
        // 空名称不参与映射；后读到的非空名称可以补上同一个 id。
        assert_eq!(names.get("p2").map(String::as_str), Some("另一个"));
        assert!(!names.contains_key(""));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_file_and_bad_json_return_empty() {
        let root = temp_root("bad");
        write_cache(&root, "user-u2-personal", "a", "not json");
        assert!(read_names(&root, "u2").is_empty());

        let absent = temp_root("absent");
        assert!(read_names(&absent, "u2").is_empty());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&absent);
    }

    /// 5.14.1+ 项目与频道合并后客户端只写 `projectlist:v2` / `projectlist:all:v2`；
    /// v2 优先于 v1，旧键只补缺（v1-only 的老客户端行为不变）。
    #[test]
    fn prefers_v2_cache_keys_and_falls_back_to_v1() {
        let root = temp_root("v2");
        write_cache(
            &root,
            "user-u3-personal",
            "a",
            r#"{"projectlist:v1":[{"projectId":"p1","name":"旧名称"},{"projectId":"p3","name":"仅旧键"}],"projectlist:v2":[{"projectId":"p1","name":"新名称"},{"projectId":"p2","name":"  "}],"projectlist:all:v2":[{"projectId":"p2","name":"全部视图"},{"projectId":"p4","name":"仅全部视图"}],"extra":[]}"#,
        );
        write_cache(
            &root,
            "user-u3",
            "b",
            r#"{"projectlist:v2":[{"projectId":"p5","name":"当前视图"},{"projectId":"p1","name":"不应覆盖"}]}"#,
        );

        let names = read_names(&root, "u3");
        assert_eq!(
            names.get("p1").map(String::as_str),
            Some("新名称"),
            "v2 优先于 v1，且先读到的 v2 名称不被另一目录覆盖"
        );
        assert_eq!(
            names.get("p2").map(String::as_str),
            Some("全部视图"),
            "v2 视图为空名时由 all 视图补上"
        );
        assert_eq!(
            names.get("p3").map(String::as_str),
            Some("仅旧键"),
            "v1 只补缺"
        );
        assert_eq!(names.get("p4").map(String::as_str), Some("仅全部视图"));
        assert_eq!(names.get("p5").map(String::as_str), Some("当前视图"));

        let _ = fs::remove_dir_all(&root);
    }
}
