import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createPinia, setActivePinia } from 'pinia';

// 在 Node 测试中替换 Tauri Git API，不打开实际项目。
Object.defineProperty(globalThis, 'window', {
  configurable: true,
  value: { __TAURI_INTERNALS__: { metadata: { currentWindow: { label: 'main' } } } },
});

const { api } = await import('../src/api');
const { useProjectStore } = await import('../src/stores/project');
const { useCommitCalendar } = await import('../src/composables/useCommitCalendar');

/***********************跳过未能读取的项目并继续统计*********************/
api.onProjectOutput = async () => () => {};
api.onProjectExit = async () => () => {};
setActivePinia(createPinia());
useProjectStore().projects = ['plain', 'missing', 'no-identity', 'git'].map(id => ({
  id, name: id, path: `/projects/${id}`, type: 'other',
}));

const gitLogPaths: string[] = [];
api.gitCheck = async path => {
  if (path.endsWith('/missing')) throw new Error('项目路径不可读');
  return !path.endsWith('/plain');
};
api.gitOwnCommits = async path => {
  gitLogPaths.push(path);
  if (path.endsWith('/no-identity')) throw new Error('未配置 Git 身份');
  return {
    identity: { name: 'Test', email: 'test@example.com' },
    commits: [{
      hash: 'abc1234', shortHash: 'abc1234', author: 'Test', email: 'test@example.com',
      date: new Date(2026, 6, 9, 12).toISOString(), message: '测试提交',
    }],
  };
};

const calendar = useCommitCalendar();
await calendar.refresh({ year: 2026, month: 6 });
assert.deepEqual(gitLogPaths.sort(), ['/projects/git', '/projects/no-identity'], '仅查询 Git 项目的提交');
assert.equal(calendar.totalCommits.value, 1, '有项目读取失败时仍统计其他项目的提交');
assert.equal(calendar.calendarDays.value.find(day => day.date === '2026-07-09')?.items[0]?.projectId, 'git');

// 命中月份缓存时不应重复查 gitOwnCommits；项目列表变更后应失效重查。
const callsAfterFirstLoad = gitLogPaths.length;
await calendar.refresh({ year: 2026, month: 6 });
assert.equal(gitLogPaths.length, callsAfterFirstLoad, '同一月份在项目列表未变时应命中缓存');

useProjectStore().projects = [...useProjectStore().projects, {
  id: 'git-2', name: 'git-2', path: '/projects/git-2', type: 'other',
}];
await calendar.refresh({ year: 2026, month: 6 });
assert.ok(gitLogPaths.length > callsAfterFirstLoad, '项目列表变化后月份缓存应失效并重新拉取');

// 从历史月点击「回到本月」应强制重新拉取而非命中旧缓存。
const now = new Date();
await calendar.refresh({ year: now.getFullYear(), month: now.getMonth() });
await calendar.goPrevMonth();
const callsBeforeGoCurrent = gitLogPaths.length;
await calendar.goCurrentMonth();
assert.ok(gitLogPaths.length > callsBeforeGoCurrent, '从历史月回到本月应强制重新拉取');

const view = readFileSync(new URL('../src/views/CommitCalendar.vue', import.meta.url), 'utf8');
assert.doesNotMatch(view, /skippedSummary|skippedProjects|expandSkipped/, '提交日历不再渲染跳过项目提示');
assert.match(view, /t\('commitCalendar\.subtitle', \{ month: range\.title, count: totalCommits \}\)/, '日历头部仍显示提交总数');

console.log('commit calendar loading tests passed');
