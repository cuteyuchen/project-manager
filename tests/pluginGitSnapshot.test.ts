import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import vm from 'node:vm';
import { execFile, type ExecFileOptionsWithStringEncoding, type ExecFileException } from 'node:child_process';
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
await store.ensureSummaryAndStatus('repo', root);
assert.equal(statuses - before, 3);
assert(store.getStatus('repo'));
await store.ensureListOverview('repo', join(root, 'src'));
assert.equal(store.getOverview('repo')?.isGitRepo, false);
assert.equal(store.getStatus('repo'), undefined);
console.log('pluginGitSnapshot tests passed');
