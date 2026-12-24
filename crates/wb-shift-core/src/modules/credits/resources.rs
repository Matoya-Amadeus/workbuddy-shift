//! 资源解析与投影：响应字段取值、资源合并、到期时间与积分结果投影。

use super::*;

use crate::modules::config::{FAILURE_KIND_FIELD, HTTP_STATUS_FIELD};

pub(super) fn first_value<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| value.get(*key))
}

pub(super) use crate::modules::config::parse_number;

pub(super) fn first_number(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| parse_number(value.get(*key)))
}

/// 解析时间字段为毫秒时间戳；纯日期字符串（`%Y-%m-%d`）补上 `date_only_hms`。
fn parse_timestamp_at(value: &Value, date_only_hms: (u32, u32, u32)) -> Option<i64> {
    if let Some(number) = parse_number(Some(value)) {
        let millis = if number.abs() < 10_000_000_000.0 {
            number * 1000.0
        } else {
            number
        };
        return Some(millis.round() as i64);
    }

    let text = value.as_str()?.trim();
    if text.is_empty() {
        return None;
    }

    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(parsed.timestamp_millis());
    }
    if let Ok(parsed) = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S") {
        return Local
            .from_local_datetime(&parsed)
            .single()
            .map(|date| date.timestamp_millis());
    }
    if let Ok(parsed) = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f") {
        return Local
            .from_local_datetime(&parsed)
            .single()
            .map(|date| date.timestamp_millis());
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(date_only_hms.0, date_only_hms.1, date_only_hms.2))
        .and_then(|date| Local.from_local_datetime(&date).single())
        .map(|date| date.timestamp_millis())
}

/// 到期时间等字段：纯日期按当日 `23:59:59`（当天结束）解析。
pub(super) fn parse_timestamp_ms(value: Option<&Value>) -> Option<i64> {
    parse_timestamp_at(value?, (23, 59, 59))
}

pub(super) fn value_at_path<'a>(mut current: &'a Value, path: &[&str]) -> Option<&'a Value> {
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

pub(super) fn resource_accounts(response: &Value) -> Vec<&Value> {
    let paths: &[&[&str]] = &[
        &["data", "Accounts"],
        &["data", "data", "Accounts"],
        &["data", "Response", "Data", "Accounts"],
        &["data", "data", "Response", "Data", "Accounts"],
        &["data", "accounts"],
        &["data", "data", "accounts"],
    ];

    for path in paths {
        if let Some(items) = value_at_path(response, path).and_then(Value::as_array) {
            return items.iter().collect();
        }
    }
    Vec::new()
}

pub(super) fn resource_packages(response: &Value) -> Vec<&Value> {
    let paths: &[&[&str]] = &[
        &["data", "Packages"],
        &["data", "data", "Packages"],
        &["data", "Response", "Data", "Packages"],
        &["data", "data", "Response", "Data", "Packages"],
        &["data", "packages"],
        &["data", "data", "packages"],
    ];

    for path in paths {
        if let Some(items) = value_at_path(response, path).and_then(Value::as_array) {
            return items.iter().collect();
        }
    }
    Vec::new()
}

pub(super) fn has_resource_accounts(response: &Value) -> bool {
    let paths: &[&[&str]] = &[
        &["data", "Accounts"],
        &["data", "data", "Accounts"],
        &["data", "Response", "Data", "Accounts"],
        &["data", "data", "Response", "Data", "Accounts"],
        &["data", "accounts"],
        &["data", "data", "accounts"],
    ];
    paths.iter().any(|path| {
        value_at_path(response, path)
            .and_then(Value::as_array)
            .is_some()
    })
}

pub(super) fn has_resource_packages(response: &Value) -> bool {
    let paths: &[&[&str]] = &[
        &["data", "Packages"],
        &["data", "data", "Packages"],
        &["data", "Response", "Data", "Packages"],
        &["data", "data", "Response", "Data", "Packages"],
        &["data", "packages"],
        &["data", "data", "packages"],
    ];
    paths.iter().any(|path| {
        value_at_path(response, path)
            .and_then(Value::as_array)
            .is_some()
    })
}

/// 到期时间：优先 DeductionEndTime/ExpiredTime；仅当 CycleEndTime 比其早超过
/// `EXPIRY_CYCLE_OVERRIDE_DAYS` 时改用周期结束时间（视前者为长期占位）。
/// 最终值距 now 超过 `FAR_FUTURE_EXPIRY_DAYS` 则视为长期有效。
pub(super) fn resolve_expire_at(raw: &Value, now: i64) -> Option<i64> {
    let deduction_end = parse_timestamp_ms(first_value(
        raw,
        &[
            "DeductionEndTime",
            "deductionEndTime",
            "ExpiredTime",
            "expiredTime",
        ],
    ));
    let cycle_end = parse_timestamp_ms(first_value(raw, &["CycleEndTime", "cycleEndTime"]));
    let override_ms = EXPIRY_CYCLE_OVERRIDE_DAYS * 24 * 3600 * 1000;
    let expire_at = match (deduction_end, cycle_end) {
        (Some(deduction), Some(cycle)) if deduction.saturating_sub(cycle) > override_ms => {
            Some(cycle)
        }
        (Some(deduction), _) => Some(deduction),
        (None, cycle) => cycle,
    };
    let far_future_ms = FAR_FUTURE_EXPIRY_DAYS * 24 * 3600 * 1000;
    expire_at.filter(|value| value.saturating_sub(now) <= far_future_ms)
}

/// 获取时间：周期型基础包的 `CreateTime` / `DeductionStartTime` 可能是首次建号时间，
/// `CycleStartTime` 才是当前周期的发放时间。按优先级取第一个可解析值；纯日期按本地零点。
fn resolve_start_at(raw: &Value) -> Option<i64> {
    [
        "CycleStartTime",
        "cycleStartTime",
        "DeductionStartTime",
        "deductionStartTime",
        "CreateTime",
        "createTime",
    ]
    .into_iter()
    .filter_map(|key| raw.get(key))
    .find_map(|value| parse_timestamp_at(value, (0, 0, 0)))
}

pub(super) fn resource_summary(raw: &Value, now: i64) -> Value {
    let slice = first_value(raw, &["SlicePeriodUsageDetails", "slicePeriodUsageDetails"])
        .and_then(Value::as_array)
        .and_then(|items| items.first());
    let total_keys = [
        "CycleCapacitySizePrecise",
        "CycleCapacitySize",
        "CycleTotalCapacity",
        "CapacitySizePrecise",
        "CapacitySize",
        "SlicePeriodCapacitySizePrecise",
        "SlicePeriodCapacitySize",
    ];
    let remaining_keys = [
        "CycleCapacityRemainPrecise",
        "CycleCapacityRemain",
        "CycleRemainCapacity",
        "CapacityRemainPrecise",
        "CapacityRemain",
        "SlicePeriodCapacityRemainPrecise",
        "SlicePeriodCapacityRemain",
    ];
    let used_keys = [
        "CycleCapacityUsedPrecise",
        "CycleCapacityUsed",
        "CycleUsedCapacity",
        "CapacityUsedPrecise",
        "CapacityUsed",
        "SlicePeriodCapacityUsedPrecise",
        "SlicePeriodCapacityUsed",
    ];
    let raw_total = first_number(raw, &total_keys)
        .or_else(|| slice.and_then(|value| first_number(value, &total_keys)));
    let raw_remaining = first_number(raw, &remaining_keys)
        .or_else(|| slice.and_then(|value| first_number(value, &remaining_keys)));
    let raw_used = first_number(raw, &used_keys)
        .or_else(|| slice.and_then(|value| first_number(value, &used_keys)));
    let total = raw_total
        .or_else(|| {
            raw_remaining
                .zip(raw_used)
                .map(|(remaining, used)| remaining + used)
        })
        .or(raw_remaining)
        .or(raw_used)
        .unwrap_or(0.0)
        .max(0.0);
    let remaining = raw_remaining
        .unwrap_or_else(|| (total - raw_used.unwrap_or(0.0)).max(0.0))
        .max(0.0);
    let used = raw_used
        .unwrap_or_else(|| (total - remaining).max(0.0))
        .max(0.0);
    let expire_at = resolve_expire_at(raw, now);
    let expired = expire_at.map(|value| value <= now).unwrap_or(false);
    let expiring_soon = expire_at
        .map(|value| value > now && value - now <= EXPIRING_SOON_DAYS * 24 * 3600 * 1000)
        .unwrap_or(false);
    let status = first_value(raw, &["Status", "status"])
        .and_then(|value| parse_number(Some(value)))
        .map(|value| value as i64);

    json!({
        "packageCode": first_value(raw, &["PackageCode", "packageCode"]),
        "packageName": first_value(raw, &["PackageName", "packageName"]),
        "total": total,
        "remaining": remaining,
        "used": used,
        "status": status,
        "expireAt": expire_at,
        "startAt": resolve_start_at(raw),
        "expired": expired,
        "expiringSoon": expiring_soon,
    })
}

pub(super) fn merge_resources(
    summary_resources: Vec<Value>,
    detail_resources: Vec<Value>,
) -> Vec<Value> {
    let detail_codes: HashSet<String> = detail_resources
        .iter()
        .filter_map(|resource| {
            first_value(resource, &["packageCode", "PackageCode"])
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let mut resources = detail_resources;
    resources.extend(summary_resources.into_iter().filter(|resource| {
        first_value(resource, &["packageCode", "PackageCode"])
            .and_then(Value::as_str)
            .map(|code| !detail_codes.contains(code))
            .unwrap_or(true)
    }));
    resources
}

/// 官方 `get-user-resource-summary` 口径的余额投影。
///
/// 官方 IDE 的「积分余额」= Σ summary `Packages[*].CycleRemainCapacity`（`$pi`），
/// 且 summary 的计入包码集合随套餐动态变化（实测：付费号不计体验版 008 的 500，免费号计入）。
/// Shift 以它为准，否则与官方余额恒差 500。
pub(super) struct BalanceBasis {
    pub total_capacity: f64,
    pub total_remaining: f64,
    /// 有效口径签名：`"summary"` = 数值与旧明细求和口径存在可感知差异（快照按换口径处理，
    /// 统计跨变点只换基线）；`"resources"` = 数值与旧公式一致（保持统计连续）。
    pub basis: &'static str,
}

/// 新三端点路径的取数结果：展示用资源（已按 summary 计入集合过滤）+ 余额口径。
pub(super) struct NormalizedResources {
    pub resources: Vec<Value>,
    /// `None` = summary 未提供（失败 / 空 `Packages`），余额回退明细求和。
    pub balance: Option<BalanceBasis>,
}

/// 有效口径判定容差：差 ≤ 一分钱（显示最小单位的一半）视为同口径。
const SUMMARY_BASIS_EPSILON: f64 = 0.005;

pub(super) fn normalized_new_resources(
    summary_response: &Value,
    paid_response: &Value,
    free_response: &Value,
    now: i64,
) -> Option<NormalizedResources> {
    let summary_ok = is_success(summary_response) && has_resource_packages(summary_response);
    let paid_ok = is_success(paid_response) && has_resource_accounts(paid_response);
    let free_ok = is_success(free_response) && has_resource_accounts(free_response);
    if !(summary_ok || paid_ok || free_ok) {
        return None;
    }

    let summary_resources: Vec<Value> = if summary_ok {
        resource_packages(summary_response)
            .into_iter()
            .map(|resource| resource_summary(resource, now))
            .collect()
    } else {
        Vec::new()
    };
    let mut detail_resources = Vec::new();
    if paid_ok {
        detail_resources.extend(
            resource_accounts(paid_response)
                .into_iter()
                .map(|resource| resource_summary(resource, now)),
        );
    }
    if free_ok {
        detail_resources.extend(
            resource_accounts(free_response)
                .into_iter()
                .map(|resource| resource_summary(resource, now)),
        );
    }

    // 官方 summary 是余额权威口径；只有它成功且**确有**计入包时才启用。空 `Packages`
    // 视为未提供（`has_resource_packages` 对空数组也返回真，不能只靠它，否则会把明细
    // 全过滤、余额打成 0）。
    if !summary_ok || summary_resources.is_empty() {
        return Some(NormalizedResources {
            resources: merge_resources(summary_resources, detail_resources),
            balance: None,
        });
    }

    let package_code = |resource: &Value| {
        first_value(resource, &["packageCode", "PackageCode"])
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let accounted: HashSet<String> = summary_resources.iter().filter_map(package_code).collect();
    // 旧公式结果（未过滤明细 + summary 补缺合并后的剩余合计）：用来判断「口径是否真的变了」。
    // 必须与未过滤明细比——与过滤后比恒相等，会永远记成同口径、失去换口径保护。
    let legacy_remaining: f64 =
        merge_resources(summary_resources.clone(), detail_resources.clone())
            .iter()
            .filter_map(|resource| resource.get("remaining").and_then(Value::as_f64))
            .sum();
    // 明细只保留 summary 计入的包码：有码但不在集合里的包（如付费号不计的体验版 008）
    // 不计入余额也不展示；无码的异常条目保留（无法归类，不误杀）。
    detail_resources.retain(|resource| match package_code(resource) {
        Some(code) => accounted.contains(&code),
        None => true,
    });
    let total_remaining: f64 = summary_resources
        .iter()
        .filter_map(|resource| resource.get("remaining").and_then(Value::as_f64))
        .sum();
    let total_capacity: f64 = summary_resources
        .iter()
        .filter_map(|resource| resource.get("total").and_then(Value::as_f64))
        .sum();
    let basis = if (total_remaining - legacy_remaining).abs() <= SUMMARY_BASIS_EPSILON {
        "resources"
    } else {
        "summary"
    };
    Some(NormalizedResources {
        resources: merge_resources(summary_resources, detail_resources),
        balance: Some(BalanceBasis {
            total_capacity,
            total_remaining,
            basis,
        }),
    })
}

pub(super) fn credit_result(account: &Value, resources: Vec<Value>, now: i64) -> Value {
    credit_result_with_balance(account, resources, None, now)
}

/// 新三端点路径的投影：余额/容量优先取官方 summary 口径，快照带有效口径签名。
pub(super) fn credit_result_from_normalized(
    account: &Value,
    normalized: NormalizedResources,
    now: i64,
) -> Value {
    credit_result_with_balance(account, normalized.resources, normalized.balance, now)
}

fn credit_result_with_balance(
    account: &Value,
    resources: Vec<Value>,
    balance: Option<BalanceBasis>,
    now: i64,
) -> Value {
    let summed_remaining: f64 = resources
        .iter()
        .filter_map(|resource| resource.get("remaining").and_then(|value| value.as_f64()))
        .sum();
    let summed_capacity: f64 = resources
        .iter()
        .filter_map(|resource| resource.get("total").and_then(|value| value.as_f64()))
        .sum();
    let (total_remaining, total_capacity, basis) = match balance {
        Some(balance) => (
            balance.total_remaining,
            balance.total_capacity,
            balance.basis,
        ),
        None => (summed_remaining, summed_capacity, "resources"),
    };
    let soonest_expire_at = resources
        .iter()
        .filter(|resource| {
            resource
                .get("remaining")
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0)
                > 0.0
        })
        .filter_map(|resource| resource.get("expireAt").and_then(|value| value.as_i64()))
        .min();
    let expiring_soon = resources.iter().any(|resource| {
        resource
            .get("expiringSoon")
            .and_then(|value| value.as_bool())
            == Some(true)
            && resource
                .get("remaining")
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0)
                > 0.0
    });
    let expired = resources.iter().any(|resource| {
        resource.get("expired").and_then(|value| value.as_bool()) == Some(true)
            && resource
                .get("remaining")
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0)
                > 0.0
    });
    let expiring_soon_remaining: f64 = resources
        .iter()
        .filter(|resource| {
            resource
                .get("expiringSoon")
                .and_then(|value| value.as_bool())
                == Some(true)
        })
        .filter_map(|resource| resource.get("remaining").and_then(|value| value.as_f64()))
        .sum();
    let expired_remaining: f64 = resources
        .iter()
        .filter(|resource| resource.get("expired").and_then(|value| value.as_bool()) == Some(true))
        .filter_map(|resource| resource.get("remaining").and_then(|value| value.as_f64()))
        .sum();
    let account_id = account.get("id").cloned().unwrap_or(Value::Null);
    let account_name = account_display_name(account);
    if let Some(account_id) = account_id.as_str() {
        let _ = credit_usage::record_snapshot(
            account_id,
            &account_name,
            total_capacity,
            total_remaining,
            variant_of(account),
            basis,
        );
    }

    json!({
        "ok": true,
        "accountId": account_id,
        "accountName": account_name,
        "updatedAt": now,
        "totalCapacity": total_capacity,
        "totalRemaining": total_remaining,
        "expiringSoonRemaining": expiring_soon_remaining,
        "expiredRemaining": expired_remaining,
        "soonestExpireAt": soonest_expire_at,
        "expiringSoon": expiring_soon,
        "expired": expired,
        "resources": resources,
    })
}

// ---------------------------------------------------------------------------
// 企业版分流（issue #167）：企业配额不在个人版资源接口里，官方按 `enterpriseId`
// 分流到 `get-enterprise-user-usage`。个人版路径不改动；企业结果输出同一
// `CreditExpiry` 结构（多一个 `unlimited` 标记）。
// ---------------------------------------------------------------------------

/// 企业配额用量（企业接口响应解析结果）。
pub(super) struct EnterpriseUsage {
    /// 总量；`-1` 表示不限量。
    pub(super) limit_num: f64,
    /// 已用量。
    pub(super) used: f64,
    /// 周期重置时间（毫秒时间戳）；解析失败为 `None`，不阻塞展示。
    pub(super) cycle_reset_at: Option<i64>,
}

/// 解析企业配额响应（纯函数，便于单测）。
///
/// 兼容三种包装形态 `{data:{data:{…}}}` / `{data:{…}}` / 字段直接位于响应顶层；
/// 字段双命名兼容（官方两处实现分别用 camelCase 与 snake_case，网关真实形态未确证）。
/// 总量缺失或非有限数字视为解析失败（`None`），由上层给出可读错误。
pub(super) fn parse_enterprise_usage(response: &Value) -> Option<EnterpriseUsage> {
    let data = response.get("data").unwrap_or(&Value::Null);
    let nested = data.get("data").unwrap_or(&Value::Null);
    for payload in [nested, data, response] {
        if !payload.is_object() {
            continue;
        }
        let Some(limit_num) = first_number(payload, &["limitNum", "limit_num"]) else {
            continue;
        };
        if !limit_num.is_finite() {
            continue;
        }
        let used = first_number(payload, &["credit", "used_num"])
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
            .max(0.0);
        let cycle_reset_at =
            parse_timestamp_ms(first_value(payload, &["cycleResetTime", "CycleResetTime"]));
        return Some(EnterpriseUsage {
            limit_num,
            used,
            cycle_reset_at,
        });
    }
    None
}

/// 积分查询失败结果（`ok:false` + 可读错误），与企业判定失败同一形态。
pub(super) fn credit_error_result(account: &Value, error: String) -> Value {
    json!({
        "ok": false,
        "accountId": account.get("id").cloned().unwrap_or(Value::Null),
        "accountName": account_display_name(account),
        "error": error,
    })
}

/// 积分查询失败结果（**带结构化失败字段**）：手里有上游响应时用这个。
///
/// 与 [`credit_error_result`] 的唯一区别是「档位透传」：`http_request`
/// （`config/failure.rs`）已经把「响应不是预期 JSON」的失败分成了四档，并写进
/// [`FAILURE_KIND_FIELD`] / [`HTTP_STATUS_FIELD`]；这里**原样复制**进结果对象，
/// 前端才有依据给出下一步动作（`src/lib/api/failure.ts` 的 `ACTION_BY_KIND`）。
///
/// **这两处字段目前是「预留字段」**：前端 `CreditExpiry` 暂不消费它们（`creditMap` 那条
/// 通道已被 `officialUsage.errors[]` 取代），但 core 用例守护这个形状。**不要因为「没人用」
/// 就删**——那是契约的加法式扩展，删了将来要用还得再改一次协议面。
///
/// 约束：
/// - `error` 仍取 [`response_error`]，**文案一个字不变**（既有单测与用户看到的话都靠它）；
/// - 响应里没有这些字段时**不写这个键**（不塞 `null`），因此纯本地错误、老服务端
///   返回的结果形状与改造前逐字段相同；
/// - 只复制协议里真实存在的两个字段，不发明新键（「动作」是界面决策，不是协议字段）。
pub(super) fn credit_failure_result(account: &Value, response: &Value) -> Value {
    let mut result = credit_error_result(account, response_error(response));
    let Some(object) = result.as_object_mut() else {
        return result;
    };
    for field in [FAILURE_KIND_FIELD, HTTP_STATUS_FIELD] {
        if let Some(value) = response.get(field) {
            object.insert(field.to_string(), value.clone());
        }
    }
    result
}

/// 企业配额响应 → `CreditExpiry`（与个人版同形，多一个 `unlimited` 标记）。
pub(super) fn enterprise_credit_result(account: &Value, response: &Value, now: i64) -> Value {
    if !is_success(response) {
        // 上游失败：透传档位，前端才能给出「重新登录 / 检查代理 / 复制诊断」。
        return credit_failure_result(account, response);
    }
    let Some(usage) = parse_enterprise_usage(response) else {
        return credit_error_result(account, "企业配额数据无法解析".to_string());
    };
    if usage.limit_num == -1.0 {
        // 不限量：数字字段置 null、资源列表为空；前端按 `unlimited` 分支展示，
        // 不写积分快照（0/0 快照会把统计页误显示成余额为 0）。
        return json!({
            "ok": true,
            "accountId": account.get("id").cloned().unwrap_or(Value::Null),
            "accountName": account_display_name(account),
            "updatedAt": now,
            "unlimited": true,
            "totalCapacity": Value::Null,
            "totalRemaining": Value::Null,
            "expiringSoonRemaining": 0,
            "expiredRemaining": 0,
            "soonestExpireAt": Value::Null,
            "expiringSoon": false,
            "expired": false,
            "resources": [],
        });
    }
    // 企业配额以单条资源（名称「企业配额」）呈现，expireAt 即周期重置时间。
    let remaining = (usage.limit_num - usage.used).max(0.0);
    let resource = json!({
        "packageCode": Value::Null,
        "packageName": "企业配额",
        "total": usage.limit_num,
        "remaining": remaining,
        "used": usage.used,
        "status": Value::Null,
        "expireAt": usage.cycle_reset_at,
        "expired": false,
        "expiringSoon": false,
    });
    let mut result = credit_result(account, vec![resource], now);
    if let Some(object) = result.as_object_mut() {
        object.insert("unlimited".to_string(), Value::Bool(false));
    }
    result
}

/// 从 `/console/accounts` 响应提取第一个账号的企业 ID（纯函数，便于单测）。
pub(super) fn enterprise_id_from_accounts(response: &Value) -> Option<String> {
    if !is_success(response) {
        return None;
    }
    let accounts = value_at_path(response, &["data", "accounts"])
        .or_else(|| value_at_path(response, &["data", "Accounts"]))
        .and_then(Value::as_array)?;
    enterprise_id_of(accounts.first()?)
}
