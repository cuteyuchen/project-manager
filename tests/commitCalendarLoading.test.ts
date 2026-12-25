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

const view = readFileSync(new URL('../src/views/CommitCalendar.vue', import.meta.url), 'utf8');
assert.doesNotMatch(view, /skippedSummary|skippedProjects|expandSkipped/, '提交日历不再渲染跳过项目提示');
assert.match(view, /t\('commitCalendar\.subtitle', \{ month: range\.title, count: totalCommits \}\)/, '日历头部仍显示提交总数');

console.log('commit calendar loading tests passed');
