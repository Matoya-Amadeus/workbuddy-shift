import { useRef } from "react";

import { AccountInfoDialog } from "@/components/account-info-dialog";
import { AccountMarkDialog } from "@/components/account-mark-dialog";
import { CodebuddyIdeSwitchAccountDialog } from "@/components/codebuddy-ide-switch-account-dialog";
import { ExportAccountsDialog } from "@/components/export-accounts-dialog";
import { ImportAccountsDialog } from "@/components/import-accounts-dialog";
import { JetbrainsSwitchDialog } from "@/components/jetbrains-switch-dialog";
import { OAuthLoginDialog, type OAuthLoggedInReport } from "@/components/oauth-login-dialog";
import { SwitchAccountDialog } from "@/components/switch-account-dialog";
import { VscodeSwitchAccountDialog } from "@/components/vscode-switch-account-dialog";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { displayName } from "@/lib/account-display";
import { accountVariant } from "@/lib/variant";
import type { AccountMeta, CheckinConfig } from "@/lib/types";

import type { AccountsPageController } from "../hooks/use-accounts-page";
import type { RenewalOwnershipController } from "../hooks/use-renewal-ownership";
import { refreshAllowed } from "../renewal-ownership";

/**
 * 账号页的全部弹窗组合：新增/导入导出、切号（WorkBuddy / CodeBuddy IDE / VS Code / JetBrains）、
 * 账号信息、CLI 接入与删除确认。开关与动作统一来自账号页控制器。
 *
 * `keepaliveConfig` 与卡片网格同源（`useKeepaliveStatus`）：账号信息弹窗的续期状态三行
 * 用同一份 `keepalive_days` 分级，不接受弹窗自己造的第二套阈值（Q10）。
 */
export function AccountDialogs({
  page,
  keepaliveConfig,
  renewal,
}: {
  page: AccountsPageController;
  keepaliveConfig: CheckinConfig | null;
  /** 续期所有权快照：「账号信息」弹窗的「立即续期」快捷动作同一道闸门。 */
  renewal: RenewalOwnershipController;
}) {
  /**
   * 「账号信息」的目标账号：**每次渲染都从账号库里取最新那条**。
   *
   * `infoTarget` 是打开弹窗那一刻的状态对象；快捷动作（立即续期 / 刷新积分）与后台保活
   * 都会改账号库，只认旧对象会让弹窗一直显示旧时间（Q18 风险项「成功后要就地刷新」）。
   * 账号被删掉时 `find` 落空，回落到旧快照把退出动画播完。
   */
  const infoAccount = page.infoTarget
    ? (page.accounts.find((account) => account.id === page.infoTarget?.id) ?? page.infoTarget)
    : null;

  /**
   * 「重新登录」弹窗要渲染的目标账号（Q27）。
   *
   * 重登成功后页面会立刻清空 `page.reloginTarget`（卡片状态随即重读），弹窗进入关闭动画。
   * 若这里直接跟着它走，那 200ms 里标题会先跳回「OAuth 扫码登录」、说明也换成「添加账号」
   * 再消失——用户会以为自己点错了。记住最后一次非空目标，关闭动画期间文案保持不变；
   * 重新打开时目标已换新，取值自然更新。
   */
  const reloginTargetRef = useRef<AccountMeta | null>(null);
  if (page.reloginTarget) reloginTargetRef.current = page.reloginTarget;
  const reloginAccount = page.reloginTarget ?? reloginTargetRef.current;

  /**
   * ISS-10（issue #100）：登录成功 = 后端把该账号的 owner 改成了 `shift`，但页面上的
   * 续期徽标读的是**另一份**快照（`useRenewalOwnership`，60 秒轮询）。不在这里顺手重读，
   * 用户登录完会看到「所有权待确认」还挂着、以为没生效。顺序上先重读账号库（Q27 原文），
   * 再重读所有权：两个请求都只读，谁先返回都不影响结果，但账号库先更新的画面更连贯。
   */
  const handleLoggedIn = (report: OAuthLoggedInReport) => {
    page.onOAuthLoggedIn(report);
    renewal.refresh();
  };

  return (
    <>
      <OAuthLoginDialog
        open={page.oauthOpen}
        onOpenChange={page.setOauthOpen}
        variant={page.effectiveVariant ?? "cn"}
        // 添加账号也要立刻重读账号库（Q27）：按 uid 合并时会覆盖已有记录，
        // 页面上的卡片同样要换到新快照，不能等用户手动刷新。
        onLoggedIn={handleLoggedIn}
      />
      {/*
        「重新登录」复用同一个 OAuth 弹窗（R13 T1.4）：同一个扫码 / 轮询体验，差别只在
        `reloginAccountId` —— 后端把采到的凭据写回这条记录，UID / 档位不一致时拒写并回错误。
        档位取**该账号自己的档位**（不是页面当前档位），否则卡片与登录档位会打架。

        Q27：`onLoggedIn` 在「凭据已写回」那一刻回调，页面立即重读账号库、丢掉上一代凭据
        的积分失败记录、收起弹窗并提示「已重新登录」——用户不再需要点一次全量刷新。
      */}
      <OAuthLoginDialog
        open={page.reloginTarget !== null}
        onOpenChange={(open) => {
          if (!open) page.setReloginTarget(null);
        }}
        variant={reloginAccount ? accountVariant(reloginAccount) : (page.effectiveVariant ?? "cn")}
        reloginAccountId={reloginAccount?.id}
        reloginAccountName={reloginAccount ? displayName(reloginAccount) : undefined}
        onLoggedIn={handleLoggedIn}
      />
      <ExportAccountsDialog
        open={page.exportOpen}
        onOpenChange={page.setExportOpen}
        accounts={page.visibleAccounts}
        onExported={page.onExported}
      />
      <ImportAccountsDialog
        open={page.importOpen}
        onOpenChange={page.setImportOpen}
        onImported={page.onImported}
        variant={page.variant}
      />
      <SwitchAccountDialog
        open={page.switchAccount !== null}
        onOpenChange={(open) => {
          if (!open) page.setSwitchAccount(null);
        }}
        account={page.switchAccount}
        renewal={renewal}
        onDone={() => {
          void page.fetchAll();
          void page.refreshCodebuddyCliStatus();
          void page.refreshCodebuddyCnIdeStatus();
        }}
      />
      <AccountInfoDialog
        open={page.infoTarget !== null}
        onOpenChange={(open) => {
          if (!open) page.setInfoTarget(null);
        }}
        account={infoAccount}
        keepaliveConfig={keepaliveConfig}
        credit={infoAccount ? page.creditMap[infoAccount.id] : undefined}
        creditLoading={infoAccount ? page.creditLoadingMap[infoAccount.id] : undefined}
        creditUpdatedAt={infoAccount ? page.creditUpdatedAtMap[infoAccount.id] : undefined}
        todayCheckedIn={infoAccount ? page.checkinMap[infoAccount.id] : undefined}
        // 旅行状态与卡片同一判据：该档位/开关没启用时传 undefined，弹窗如实写「未获取」。
        travelStatus={
          infoAccount && page.autoTravelEnabled ? page.travelMap[infoAccount.id] : undefined
        }
        // 快捷动作全部复用账号页 handler：结果提示与 `kept_plaintext` 分支不由弹窗另写一份。
        // 续期动作与卡片同一道闸门：后端 allowed=false 或本机只读时不传 handler
        // （按钮置灰），原因见卡片上方的续期状态行。
        onRefreshToken={
          infoAccount && refreshAllowed(renewal.role, renewal.map.get(infoAccount.id))
            ? page.onRefresh
            : undefined
        }
        onRefreshCredits={page.onRefreshAccountCredits}
        onRelogin={(account) => {
          // 「重新登录」会打开扫码弹窗：先关掉信息弹窗，避免两个弹窗叠在一起。
          page.setInfoTarget(null);
          page.setReloginTarget(account);
        }}
        onSaved={() => {
          void page.fetchAll();
        }}
      />
      {/* 账号标记（R5-04）：卡片图标与「…」菜单都打开这一个弹窗；积分 / 限额用于智能提示。 */}
      <AccountMarkDialog
        open={page.markTarget !== null}
        onOpenChange={(open) => {
          if (!open) page.setMarkTarget(null);
        }}
        account={page.markTarget}
        credit={page.markTarget ? page.creditMap[page.markTarget.id] : undefined}
        rateLimits={page.markTarget ? page.rateLimitMap[page.markTarget.id] : undefined}
        onSaved={() => {
          void page.fetchAll();
        }}
      />
      <CodebuddyIdeSwitchAccountDialog
        open={page.codebuddyIdeSwitchAccount !== null}
        onOpenChange={(open) => {
          if (!open) page.setCodebuddyIdeSwitchAccount(null);
        }}
        account={page.codebuddyIdeSwitchAccount}
        variant={page.variant}
        ideStatus={page.codebuddyCnIde}
        renewal={renewal}
        onDone={() => {
          // 切号成功会写入「最近切换」时间戳（issue #184），必须重拉账号库徽标才会变。
          void page.fetchAll();
          void page.refreshCodebuddyCnIdeStatus();
        }}
      />
      <VscodeSwitchAccountDialog
        open={page.vscodeSwitchAccount !== null}
        onOpenChange={(open) => {
          if (!open) page.setVscodeSwitchAccount(null);
        }}
        account={page.vscodeSwitchAccount}
        vscodeExtStatus={page.vscodeExt}
        onDone={() => {
          void page.fetchAll();
          void page.refreshVscodeExtStatus();
        }}
      />
      <JetbrainsSwitchDialog
        open={page.jetbrainsSwitchTarget !== null}
        onOpenChange={(open) => {
          if (!open) page.setJetbrainsSwitchTarget(null);
        }}
        account={page.jetbrainsSwitchTarget}
        jetbrainsStatus={page.jetbrains}
        onDone={() => {
          void page.fetchAll();
          void page.refreshJetbrainsStatus();
        }}
      />

      {/* 接入/升级 CLI 认证确认（桌面 App 不支持 window.confirm） */}
      <Dialog open={page.installConfirmOpen} onOpenChange={page.setInstallConfirmOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              {page.codebuddyUsesSettingsEnv
                ? "更新 CodeBuddy CLI 认证"
                : page.codebuddyCli?.configured || page.codebuddyCli?.migrationRequired
                  ? "升级 CodeBuddy CLI helper"
                  : "接入 CodeBuddy CLI"}
            </DialogTitle>
            <DialogDescription>
              {page.codebuddyUsesSettingsEnv ? (
                <>
                  将把当前账号的认证 Token 写入
                  <code className="mx-1 rounded bg-muted px-1">~/.codebuddy/settings.json</code>
                  的 <code className="mx-1 rounded bg-muted px-1">env.CODEBUDDY_AUTH_TOKEN</code>。
                  其他配置会保留；更新只影响后续加载的会话，当前运行会话不会切换。是否继续？
                </>
              ) : (
                <>
                  {page.codebuddyCli?.configured || page.codebuddyCli?.migrationRequired ? "升级" : "接入"}会自动写入
                  <code className="mx-1 rounded bg-muted px-1">~/.codebuddy-rotate/helper.cjs</code>
                  并更新
                  <code className="mx-1 rounded bg-muted px-1">~/.codebuddy/settings.json</code>
                  的 apiKeyHelper 配置，是否继续？
                </>
              )}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => page.setInstallConfirmOpen(false)}>
              取消
            </Button>
            <Button onClick={() => void page.confirmInstallCodebuddyCli()}>继续</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* 切换 CodeBuddy CLI 确认（桌面 App 不支持 window.confirm） */}
      <Dialog open={page.cliSwitchTarget !== null} onOpenChange={(open) => !open && page.setCliSwitchTarget(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>切换 CodeBuddy CLI</DialogTitle>
            <DialogDescription>
              将把 CodeBuddy CLI 默认账号设为「{page.cliSwitchTarget ? displayName(page.cliSwitchTarget) : ""}」。
              确认后会关闭正在运行的 CodeBuddy CLI 会话，当前会话会中断；重新打开 CLI 后新账号才会生效。
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => page.setCliSwitchTarget(null)}>
              取消
            </Button>
            <Button onClick={() => void page.confirmSwitchCodebuddyCli()}>
              关闭 CLI 并切换
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* 删除账号确认 */}
      <Dialog open={page.deleteTarget !== null} onOpenChange={(open) => !open && page.setDeleteTarget(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>删除账号</DialogTitle>
            <DialogDescription>
              确定删除账号「{page.deleteTarget ? displayName(page.deleteTarget) : ""}」？
              此操作不可撤销。
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => page.setDeleteTarget(null)}>
              取消
            </Button>
            <Button variant="destructive" onClick={() => void page.confirmDelete()}>
              删除
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
