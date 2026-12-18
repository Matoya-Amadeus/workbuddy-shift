import { useEffect, useMemo, useState } from "react";

import * as api from "@/lib/api";
import type { AccountMeta, CheckinConfig } from "@/lib/types";

import { fetchTodayCheckinInfoMap, type CheckinSnapshot } from "./fetch-maps";

interface Options {
  visibleAccounts: AccountMeta[];
  /** 当前档位是否提供签到接口（#119 起两档都支持；保留入参供信号守卫）。 */
  checkinAvailable: boolean;
}

/**
 * 签到相关的只读配置与今日状态（含本月累计天数 / 阶梯进度）。
 *
 * 自动签到配置只用于决定卡片是否展示「自动签到已关闭」chip、以及查询/刷新时跳过哪些
 * 账号；控制入口在设置页。配置读取失败按空名单处理，不打扰用户。
 */
export function useCheckinSignals({ visibleAccounts, checkinAvailable }: Options) {
  /** 账号 id -> 今日签到快照（含累计天数 / 阶梯奖励；缺失 = 查询中/未知） */
  const [checkinInfoMap, setCheckinInfoMap] = useState<Record<string, CheckinSnapshot>>({});
  /** 账号 id -> 今日是否已签到（由快照派生，兼容既有调用方）。 */
  const checkinMap = useMemo<Record<string, boolean>>(
    () =>
      Object.fromEntries(
        Object.entries(checkinInfoMap).map(([id, snapshot]) => [id, snapshot.todayCheckedIn]),
      ),
    [checkinInfoMap],
  );
  const [autoCheckinConfig, setAutoCheckinConfig] = useState<CheckinConfig | null>(null);
  /** 配置是否已读取完毕（成功或失败）：区分「尚未读到」与「读取失败」。 */
  const [autoCheckinSettled, setAutoCheckinSettled] = useState(false);

  useEffect(() => {
    let cancelled = false;
    void api
      .getAutoCheckinConfig()
      .then((config) => {
        if (!cancelled) setAutoCheckinConfig(config);
      })
      .catch(() => {
        /* 配置读取失败：按空名单处理 */
      })
      .finally(() => {
        if (!cancelled) setAutoCheckinSettled(true);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  /** 关闭自动签到的账号 id（配置未读到/读取失败 = 空名单）。 */
  const excludedCheckinIds = useMemo(
    () => new Set(autoCheckinConfig?.excluded_account_ids ?? []),
    [autoCheckinConfig],
  );

  /** 今日签到状态只查未关闭自动签到的账号；配置就绪前不发请求。 */
  const autoCheckinAccountIds = useMemo(() => {
    if (!checkinAvailable || !autoCheckinSettled) return [];
    return visibleAccounts
      .filter((account) => !excludedCheckinIds.has(account.id))
      .map((account) => account.id);
  }, [visibleAccounts, checkinAvailable, autoCheckinSettled, excludedCheckinIds]);

  useEffect(() => {
    if (!autoCheckinAccountIds.length) return;
    let cancelled = false;
    void fetchTodayCheckinInfoMap(autoCheckinAccountIds, () => cancelled).then((next) => {
      if (!cancelled && Object.keys(next).length > 0) {
        setCheckinInfoMap((prev) => ({ ...prev, ...next }));
      }
    });
    return () => {
      cancelled = true;
    };
  }, [autoCheckinAccountIds]);

  return { checkinMap, checkinInfoMap, setCheckinInfoMap, excludedCheckinIds, autoCheckinSettled };
}
