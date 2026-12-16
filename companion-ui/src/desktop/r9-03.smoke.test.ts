/**
 * R9-03 的 UI 侧面：项目名标签、座位释放、死链与第二行文案。
 *
 * 现场（2026-11-28）：卡片第一行是原始工作区目录 `2026_11_16_13-46-13`（旧正则只认连字符），
 * 第二行是整段首条用户消息；幽灵会话变成 `unknown` 后仍永久占座；`s1` 被拼成
 * `workbuddy://chat/s1` 打开空页面。
 */
import { describe, expect, it } from 'vitest';
import { railProjectLabel } from './project-label.js';
import { assignSessions, sessionHeadline } from '../monitor/model.js';
import { agentSessionLink, workBuddySessionLink } from '../monitor/session-link.js';
import type { Session, SessionStatus } from '../types/snapshot.js';

/** 一个字段齐全的会话；用例只覆盖关心的字段。 */
function session(patch: Partial<Session> & {id: string}): Session {
  return {
    source: 'workbuddy',
    sessionId: patch.id.replace(/^workbuddy:/, ''),
    cwd: '',
    title: '',
    roundId: 'r1',
    startedAt: 0,
    updatedAt: 0,
    status: 'running',
    steps: [],
    pending: [],
    tokens: null,
    endedAt: null,
    project: '',
    stale: false,
    elapsed: 0,
    progress: null,
    ...patch,
  };
}

describe('project label', () => {
  it('recognises both generated workspace timestamp formats', () => {
    for (const project of ['2026_11_16_13-46-13', '2026-11-16-13-46-13']) {
      expect(railProjectLabel({source: 'workbuddy', project}, 'WorkBuddy')).toBe('任务 · 11/16 13:46');
    }
  });

  it('treats the third-generation generated name as a task, not raw digits', () => {
    // 新版客户端给「无归属项目」会话的临时空间：紧凑时间戳 + 随机串。
    for (const project of ['20261205145652-y1rm9lu9', '202612091615-nw9gv2tv']) {
      expect(railProjectLabel({source: 'workbuddy', project}, 'WorkBuddy')).toBe('任务');
    }
  });

  it('keeps a real folder name and an impossible date unchanged', () => {
    expect(railProjectLabel({source: 'workbuddy', project: 'ResumeForge'}, 'WorkBuddy')).toBe('ResumeForge');
    // 日期合法性校验保留：45 月 99 时不能编出一个「任务」。
    expect(railProjectLabel({source: 'workbuddy', project: '2026_45_99_99-99-99'}, 'WorkBuddy'))
      .toBe('2026_45_99_99-99-99');
    // 其它来源不套 WorkBuddy 的规则。
    expect(railProjectLabel({source: 'codex', project: '2026_11_16_13-46-13'}, 'Codex'))
      .toBe('2026_11_16_13-46-13');
    // 没有工作区时回退到来源名。
    expect(railProjectLabel({source: 'workbuddy'}, 'WorkBuddy')).toBe('WorkBuddy');
  });
});

describe('seat allocation', () => {
  it('releases a seat held by an unknown session', () => {
    const ghost = session({id: 'workbuddy:s1', status: 'unknown', project: 'workbuddy', title: 'hi'});
    const active = session({id: 'workbuddy:a', status: 'running'});
    const slots = assignSessions([ghost.id, active.id], [ghost, active]);
    expect(slots[0]).toBeNull();
    // `unknown` 不在 ACTIVE 里，释放后不会被重新分配。
    expect(slots).not.toContain(ghost.id);
    expect(slots).toContain(active.id);
  });
});

describe('dead links', () => {
  const id = '2db481ec-4265-46dc-a497-10b119927240';

  it('offers no link when the client database no longer has the session', () => {
    const gone = {source: 'workbuddy', sessionId: id, agentType: 'workbuddy', openable: false};
    expect(agentSessionLink(gone)).toBeNull();
    expect(workBuddySessionLink(gone)).toBeNull();
  });

  it('keeps the link when openable is absent or true', () => {
    const unknown = {source: 'workbuddy', sessionId: id, agentType: 'workbuddy'};
    expect(agentSessionLink(unknown)).toBe(`workbuddy://chat/${id}`);
    expect(workBuddySessionLink(unknown)).toBe(`workbuddy://chat/${id}`);
    const open = {...unknown, openable: true};
    expect(agentSessionLink(open)).toBe(`workbuddy://chat/${id}`);
    // 国际版走自己的 scheme；`openable=false` 对它同样生效。
    const international = {...unknown, agentType: 'workbuddy-ai'};
    expect(agentSessionLink(international)).toBe(`workbuddy-ai://chat/${id}`);
    expect(agentSessionLink({...international, openable: false})).toBeNull();
    // 其它来源不受这个字段影响。
    expect(agentSessionLink({source: 'codex', sessionId: id, openable: false})).toBe(`codex://threads/${id}`);
  });
});

describe('card headline', () => {
  it('never repeats the project name on a WorkBuddy card', () => {
    const empty = session({id: 'workbuddy:a', project: '2026_11_16_13-46-13'});
    expect(sessionHeadline(empty, 'running')).toBe('新会话');
    // 只有项目名可回退时（标题为空、project 缺失）也一样。
    expect(sessionHeadline(session({id: 'workbuddy:b'}), 'running')).toBe('新会话');
    // 标题与项目同名时不再重复。
    const same = session({id: 'workbuddy:c', project: 'ResumeForge', title: 'ResumeForge'});
    expect(sessionHeadline(same, 'running')).toBe('新会话');
  });

  it('shows the real session name and falls back to the last activity', () => {
    const named = session({id: 'workbuddy:d', project: 'ResumeForge', title: '了解 workbuddy-shift 代码结构'});
    expect(sessionHeadline(named, 'running')).toBe('了解 workbuddy-shift 代码结构');
    const busy = session({
      id: 'workbuddy:e',
      project: 'ResumeForge',
      status: 'running' as SessionStatus,
      steps: [{id: 't1', ts: 1, label: 'Bash'}],
    });
    expect(sessionHeadline(busy, 'running')).toBe('Bash');
  });

  it('keeps the previous fallback for non-WorkBuddy cards', () => {
    const codex = session({id: 'codex:x', source: 'codex', project: 'ResumeForge'});
    expect(sessionHeadline(codex, 'running')).toBe('ResumeForge');
    expect(sessionHeadline(session({id: 'codex:y', source: 'codex'}), 'running')).toBe('运行中');
  });
});
