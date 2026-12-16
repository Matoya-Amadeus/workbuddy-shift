/**
 * A human label for work directories that are generated as session IDs.
 *
 * WorkBuddy 的工作区目录有三代命名：
 * - `2026-11-16-13-46-13`（连字符，旧）；
 * - `2026_11_16_13-46-13`（日期用下划线、时间用连字符，当前版本实测）；
 * - `20261205145652-y1rm9lu9`（紧凑时间戳 + 随机串，新版客户端为「无归属项目」的会话临时生成）。
 *
 * 只认第一种时，第二种会原样显示成文件夹名「2026_11_16_13-46-13」，卡片第一行就成了一段
 * 无意义的数字；第三代完全不匹配，同样会把 `20261205145652-y1rm9lu9` 摆到第一行。这里三种
 * 都认，仍然保留日期合法性校验（`2026_13_45_99-99-99` 之类必须继续原样显示）。
 */
const TASK_DIR = /^(\d{4})[-_](\d{2})[-_](\d{2})[-_](\d{2})[-_](\d{2})[-_](\d{2})$/;
/**
 * 第三代生成名：`<yyyyMMddHHmm[ss]>-<8 位随机串>`。
 *
 * 时间前缀不可解析成日期（只是紧凑数字），因此统一显示成「任务」而不是具体时刻——它本来
 * 就没有对应的用户意图时间，编一个时刻反而误导。
 */
const GENERATED_DIR = /^\d{12}(?:\d{2})?-[a-z0-9]{8}$/i;

export function railProjectLabel(session: {source: string; project?: string}, provider: string): string {
  const project = session.project?.trim();
  if (!project || project === session.source) return provider;
  if (session.source === 'workbuddy') {
    const task = TASK_DIR.exec(project);
    if (task) {
      const [, year, month, day, hour, minute, second] = task;
      const date = new Date(Date.UTC(+year, +month - 1, +day, +hour, +minute, +second));
      if (date.getUTCFullYear() === +year && date.getUTCMonth() + 1 === +month && date.getUTCDate() === +day
        && date.getUTCHours() === +hour && date.getUTCMinutes() === +minute && date.getUTCSeconds() === +second) {
        return `任务 · ${month}/${day} ${hour}:${minute}`;
      }
    }
    // 第三代生成名：时间前缀不可当日期解析，统一说成「任务」。
    if (GENERATED_DIR.test(project)) return '任务';
  }
  return project;
}
