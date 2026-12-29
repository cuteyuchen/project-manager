import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import vm from 'node:vm';
import { execFile, execFileSync, type ExecFileOptionsWithStringEncoding, type ExecFileException } from 'node:child_process';
import { createPinia, setActivePinia } from 'pinia';
import { summarizeGitStatus } from '../src/utils/projectGitOverview.ts';

const require = createRequire(import.meta.url);
const root = process.cwd();
let running = 0, peak = 0, statuses = 0;
const context = vm.createContext({
  process, Buffer, URL, console, setTimeout, clearTimeout, setInterval, clearInterval,
  window: {}, ztools: {},
  require(id: string) {
    if (id !== 'child_process') return require(id);
    return { ...require(id), execFile(command: string, args: string[], options: ExecFileOptionsWithStringEncoding,
      done: (error: ExecFileException | null, stdout: string, stderr: string) => void) {
      if (command === 'git' && args[0] === 'status') statuses++;
      peak = Math.max(peak, ++running);
      return execFile(command, args, options, (err, out, stderr) => {
        running--;
        done(err, out, stderr);
      });
    } };
  },
});
vm.runInContext(readFileSync('ztools/preload.js', 'utf8'), context);
const { services } = context.window;
const parsed = context.parseGitSnapshot([
  '# branch.head main', '# branch.upstream origin/main', '# branch.ab +2 -3',
  '1 MM N... 100644 100644 100644 abc def 两处改动.ts',
  '2 R. N... 100644 100644 100644 abc def R100 new -> name.ts', 'old name.ts',
  'u UU N... 100644 100644 100644 100644 a b c merge.ts',
  '? 子目录/换\n行.ts', '',
].join('\0'));
assert.equal(parsed.head, 'main');
assert.equal(parsed.upstream, 'origin/main');
assert.equal(parsed.files.staged[1].old_path, 'old name.ts');
assert.equal(parsed.files.staged[1].path, 'new -> name.ts');
assert.equal(parsed.files.untracked[0].path, '子目录/换\n行.ts');
assert.equal(parsed.files.conflicted[0].path, 'merge.ts');
assert.equal(parsed.files.unstaged[0].path, '两处改动.ts');
assert.deepEqual(summarizeGitStatus(parsed.files, true), {
  isGitRepo: true, modified: 2, added: 1, deleted: 0, conflicted: 1, total: 4,
  clean: false, ahead: 2, behind: 3,
});

// Use the current checkout read-only, never stage files or create a repository.
assert.equal(await services.gitCheck(join(root, 'src')), false);
assert((await Promise.all(Array.from({ length: 9 }, () => services.gitCheck(root)))).every(Boolean));
assert(peak > 0 && peak <= 4);
const [summary, files] = await Promise.all([services.gitSummary(root), services.gitStatus(root)]);
assert.equal(statuses, 1);
assert.equal(summary.staged_count, files.staged.length);
assert.equal(summary.unstaged_count, files.unstaged.length);
assert.equal(summary.untracked_count, files.untracked.length);
await assert.rejects(services.gitStatus(join(root, 'package.json')));

Object.defineProperty(globalThis, 'window', { configurable: true, value: {
  __TAURI_INTERNALS__: { metadata: { currentWindow: { label: 'main' } } },
  clearTimeout, setTimeout,
} });
// The Tauri adapter reads currentWindow during module evaluation, after the test host exists.
const { api } = await import('../src/api');
const { useGitStore } = await import('../src/stores/git');
api.gitCheck = services.gitCheck;
api.gitStatus = services.gitStatus;
api.gitSummary = services.gitSummary;
setActivePinia(createPinia());
const store = useGitStore();
const before = statuses;
await Promise.all([store.ensureListOverview('repo', root), store.ensureListOverview('repo', root)]);
await store.ensureListOverview('repo', root);
assert.equal(statuses - before, 1);
assert.equal(store.getOverview('repo')?.isGitRepo, true);
assert.equal(store.getStatus('repo'), undefined);
await store.ensureListOverview('repo', root, true);
assert.equal(statuses - before, 2);

// autoFetch 只刷新 summary 时，应把最新 ahead/behind 同步到列表概览缓存。
api.gitSummary = async () => ({
  branch: 'main', is_detached: false, ahead: 1, behind: 4, has_remote: true,
  remote_name: 'origin', upstream: 'origin/main', has_conflicts: false,
  conflicted_count: 0, staged_count: 0, unstaged_count: 0, untracked_count: 0,
  operation_state: null,
});
await store.refreshSummary('repo', root);
assert.equal(store.getOverview('repo')?.ahead, 1);
assert.equal(store.getOverview('repo')?.behind, 4);
api.gitSummary = services.gitSummary;

// 冷存储模式下 ensureListOverview 不应继续发起 gitStatus。
store.setColdStorage(true);
const coldBefore = statuses;
await store.ensureListOverview('repo', root);
assert.equal(statuses, coldBefore);
store.setColdStorage(false);

await store.ensureSummaryAndStatus('repo', root);
assert.equal(statuses - before, 3);
assert(store.getStatus('repo'));
await store.ensureListOverview('repo', join(root, 'src'));
assert.equal(store.getOverview('repo')?.isGitRepo, false);
assert.equal(store.getStatus('repo'), undefined);

// 验证 gitCheck 错误语义以及 gitOwnCommits 对跨月 rebase/amend 提交的处理。
const scratchDir = mkdtempSync(join(tmpdir(), 'pm-git-snapshot-'));
try {
  await assert.rejects(
    services.gitCheck(join(scratchDir, 'missing-dir')),
    /not accessible/,
    '路径不可访问时 gitCheck 应抛错以保留重试机会',
  );
  const brokenRepo = join(scratchDir, 'broken-git');
  mkdirSync(join(brokenRepo, '.git'), { recursive: true });
  assert.equal(await services.gitCheck(brokenRepo), false, '损坏的 .git 目录应判定为非仓库而非抛错');

  const rebasedRepo = join(scratchDir, 'rebased-repo');
  mkdirSync(rebasedRepo, { recursive: true });
  execFileSync('git', ['init'], { cwd: rebasedRepo, windowsHide: true });
  execFileSync('git', ['config', 'user.name', 'Test Author'], { cwd: rebasedRepo, windowsHide: true });
  execFileSync('git', ['config', 'user.email', 'author+test@example.com'], { cwd: rebasedRepo, windowsHide: true });
  writeFileSync(join(rebasedRepo, 'a.txt'), 'hello\n', 'utf8');
  execFileSync('git', ['add', 'a.txt'], { cwd: rebasedRepo, windowsHide: true });
  execFileSync('git', ['commit', '-m', 'authored in march, rebased in april'], {
    cwd: rebasedRepo,
    windowsHide: true,
    env: {
      ...process.env,
      GIT_AUTHOR_DATE: '2026-03-31T23:30:00+08:00',
      GIT_COMMITTER_DATE: '2026-04-02T10:00:00+08:00',
    },
  });

  const marchCommits = await services.gitOwnCommits(rebasedRepo, '2026-03-01', '2026-04-01');
  assert.equal(marchCommits.commits.length, 1, '作者日期在 3 月但提交日期在 4 月的提交不应被漏掉');
  assert.equal(marchCommits.commits[0].message, 'authored in march, rebased in april');
  const isoBoundaryCommits = await services.gitOwnCommits(
    rebasedRepo,
    '2026-03-01T00:00:00+08:00',
    '2026-04-01T00:00:00+08:00',
  );
  assert.equal(isoBoundaryCommits.commits.length, 1, 'gitOwnCommits 应兼容带时区的 ISO 边界参数');
} finally {
  rmSync(scratchDir, { recursive: true, force: true });
}
console.log('pluginGitSnapshot tests passed');
