import assert from 'node:assert';
import { readFileSync } from 'node:fs';

// 从插件端 preload 中提取命令改写逻辑，直接验证真实实现而不是复制品
const source = readFileSync(new URL('../utools/preload.js', import.meta.url), 'utf8');
const start = source.indexOf('const PNPM_INSTALL_SUBCOMMANDS');
assert.ok(start > 0, 'preload.js 中未找到 withNonInteractiveInstallFlag');

// 取到该函数结尾（顶格的 }）为止，兼容 CRLF
const body = source.slice(start);
const fnMatch = body.match(/function withNonInteractiveInstallFlag\(command\) \{[\s\S]*?\n\}/);
assert.ok(fnMatch, 'preload.js 中未找到 withNonInteractiveInstallFlag 实现');

const factory = new Function(
  `${body.slice(0, (fnMatch.index ?? 0) + fnMatch[0].length)}; return withNonInteractiveInstallFlag;`,
) as () => (command: string) => string;
const withFlag = factory();

const appends = (command: string) => withFlag(command) !== command;

// 需要补开关：pnpm 安装类命令（裸命令 / .cmd / corepack js / nvm cjs）
assert.ok(appends('pnpm install'));
assert.ok(appends('pnpm install --frozen-lockfile'));
assert.ok(appends('pnpm i'));
assert.ok(appends('pnpm add lodash'));
assert.ok(appends('pnpm.cmd install'));
assert.ok(appends('"D:\\nvm\\v24.14.1\\node.exe" "D:\\nvm\\v24.14.1\\node_modules\\pnpm\\bin\\pnpm.cjs" install'));

// 不能动：其他包管理器、非安装子命令、组合命令
assert.strictEqual(withFlag('npm install'), 'npm install');
assert.strictEqual(withFlag('yarn install'), 'yarn install');
assert.strictEqual(withFlag('pnpm run dev'), 'pnpm run dev');
assert.strictEqual(withFlag('pnpm dlx foo'), 'pnpm dlx foo');
assert.strictEqual(withFlag('pnpm install && pnpm build'), 'pnpm install && pnpm build');
assert.strictEqual(withFlag('pnpm install | tee log.txt'), 'pnpm install | tee log.txt');

// 开关必须落在命令末尾，保持 pnpm 选项可解析
assert.strictEqual(
  withFlag('pnpm install'),
  'pnpm install --config.confirm-modules-purge=false',
);

console.log('pnpm-flag-guard: 全部用例通过');
