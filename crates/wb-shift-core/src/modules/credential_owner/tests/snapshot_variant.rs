// 续期所有权快照条目带档位：前端顶部状态条按当前档位计数。

use super::{lock_env, shift_account, Sandbox};
use crate::modules::credential_owner::gate::renewal_ownership_snapshot_with_ide_uids;
use serde_json::json;

/// 每个条目必须带 `variant`（`cn` / `ai`）：账号页横幅只显示一个档位，却按全部账号
/// 计数时会把另一档位的「官方客户端持有」算到当前页头上。
#[tokio::test]
async fn snapshot_entries_carry_their_variant() {
    let _env = lock_env().await;
    let _sandbox = Sandbox::new("snapshot-variant");
    let cn = shift_account("acc-cn", "rt-cn");
    let mut ai = shift_account("acc-ai", "rt-ai");
    ai["variant"] = json!("ai");
    crate::modules::account::save_accounts(&[cn, ai]).expect("写账号库");

    let snapshot = renewal_ownership_snapshot_with_ide_uids(None, None);
    let entries = snapshot["accounts"].as_array().expect("accounts 数组");
    let variant_of_id = |id: &str| {
        entries
            .iter()
            .find(|entry| entry["accountId"] == json!(id))
            .expect("账号条目")["variant"]
            .clone()
    };

    assert_eq!(variant_of_id("acc-cn"), json!("cn"));
    assert_eq!(variant_of_id("acc-ai"), json!("ai"));
}
