import assert from 'node:assert/strict';
import type { GitFileStatus, GitStatusResult } from '../src/types.ts';
import { summarizeGitStatus } from '../src/utils/projectGitOverview.ts';

function file(path: string, status: GitFileStatus['status'], staged = false): GitFileStatus {
  return { path, status, staged };
}

function status(overrides: Partial<GitStatusResult> = {}): GitStatusResult {
  return { staged: [], unstaged: [], untracked: [], conflicted: [], ...overrides };
}

assert.deepEqual(summarizeGitStatus(status({ unstaged: [file('a.ts', 'modified')] }), true), {
  isGitRepo: true, modified: 1, added: 0, deleted: 0, conflicted: 0, total: 1, clean: false, ahead: 0, behind: 0,
});
assert.equal(summarizeGitStatus(status({ staged: [file('a.ts', 'added', true)] }), true)?.added, 1);
assert.equal(summarizeGitStatus(status({ unstaged: [file('a.ts', 'deleted')] }), true)?.deleted, 1);
assert.equal(summarizeGitStatus(status({ conflicted: [file('a.ts', 'conflicted')] }), true)?.conflicted, 1);
assert.equal(
  summarizeGitStatus(status({ staged: [file('a.ts', 'modified', true)], unstaged: [file('a.ts', 'modified')] }), true)?.total,
  1,
  'staged 与 unstaged 同一路径只计一次',
);
assert.equal(summarizeGitStatus(status({ untracked: [file('a.ts', 'untracked')] }), true)?.added, 1);
assert.equal(summarizeGitStatus(status({ staged: [file('a.ts', 'renamed', true)] }), true)?.modified, 1);
assert.equal(summarizeGitStatus(status(), true)?.clean, true);
assert.equal(summarizeGitStatus(undefined, false)?.clean, true);
assert.deepEqual(
  summarizeGitStatus(status({
    staged: [file('same.ts', 'modified', true), file('deleted.ts', 'deleted', true)],
    unstaged: [file('same.ts', 'added'), file('deleted.ts', 'modified')],
    conflicted: [file('conflict.ts', 'conflicted'), file('same.ts', 'conflicted')],
  }), true),
  { isGitRepo: true, modified: 0, added: 0, deleted: 1, conflicted: 2, total: 3, clean: false, ahead: 0, behind: 0 },
  '跨多个 bucket 时按路径和状态优先级合并',
);

/***********************远程领先/落后随工作区状态一起汇总*********************/

const withRemote = summarizeGitStatus(
  status(),
  true,
  { ahead: 2, behind: 3 } as Parameters<typeof summarizeGitStatus>[2],
);
assert.equal(withRemote?.clean, true, '工作区干净不代表与远程同步');
assert.equal(withRemote?.behind, 3, 'behind 要透传到列表行，用于标记「有新提交可拉取」');
assert.equal(withRemote?.ahead, 2);

assert.equal(summarizeGitStatus(status(), true)?.behind, 0, '没有 summary 时按 0 处理');
assert.equal(summarizeGitStatus(undefined, false)?.behind, 0, '非 Git 项目不应带远程标记');

console.log('projectGitOverview tests passed');
