import assert from 'node:assert/strict';
import {
  parseGitDiff,
  DIFF_RENDER_LINE_LIMIT,
  DIFF_LINE_DISPLAY_LIMIT,
} from '../src/utils/gitDiffParse';

/***********************基础解析*********************/

const basicDiff = [
  'diff --git a/src/a.ts b/src/a.ts',
  'index 1111111..2222222 100644',
  '--- a/src/a.ts',
  '+++ b/src/a.ts',
  '@@ -1,3 +1,4 @@',
  ' const keep = 1;',
  '-const removed = 2;',
  '+const added = 2;',
  '+const extra = 3;',
  ' export default keep;',
].join('\n');

const basic = parseGitDiff(basicDiff);
assert.equal(basic.hunks.length, 1, '应解析出一个 hunk');
assert.equal(basic.headers.length, 4, 'hunk 之前的 4 行文件头都要保留');
assert.equal(basic.headers[0], 'diff --git a/src/a.ts b/src/a.ts');
assert.equal(basic.adds, 2);
assert.equal(basic.dels, 1);
assert.equal(basic.truncated, false);
assert.equal(basic.clampedLines, 0);

const [firstHunk] = basic.hunks;
assert.equal(firstHunk.header, '@@ -1,3 +1,4 @@');
assert.deepEqual(
  firstHunk.lines.map(line => line.type),
  ['context', 'del', 'add', 'add', 'context'],
);
assert.deepEqual(
  firstHunk.lines.map(line => [line.oldNum, line.newNum]),
  [[1, 1], [2, undefined], [undefined, 2], [undefined, 3], [3, 4]],
  '行号要按 hunk 起始行推进',
);
assert.deepEqual(
  firstHunk.lines.map(line => line.content),
  ['const keep = 1;', 'const removed = 2;', 'const added = 2;', 'const extra = 3;', 'export default keep;'],
);

/***********************结尾换行与无换行标记*********************/

const trailing = parseGitDiff(`${basicDiff}\n`);
assert.equal(trailing.hunks[0].lines.length, 5, '结尾换行不应多出一行空上下文');
assert.equal(trailing.adds, 2);
assert.equal(trailing.dels, 1);

const noNewline = parseGitDiff([
  'diff --git a/a.txt b/a.txt',
  '--- a/a.txt',
  '+++ b/a.txt',
  '@@ -1 +1 @@',
  '-old',
  '\\ No newline at end of file',
  '+new',
].join('\n'));
assert.equal(noNewline.hunks[0].lines.length, 2, '\\ No newline 行不是内容行');
assert.equal(noNewline.hunks[0].lines[1].newNum, 1, '\\ No newline 不能推进行号');

/***********************删除以 -- 开头的行不能丢失*********************/

const dashed = parseGitDiff([
  'diff --git a/a.md b/a.md',
  '--- a/a.md',
  '+++ b/a.md',
  '@@ -1,1 +0,0 @@',
  '--- removed heading',
].join('\n'));
assert.equal(dashed.dels, 1, '以 --- 开头的删除行不能被当成文件头跳过');
assert.equal(dashed.hunks[0].lines[0].content, '-- removed heading');

/***********************行数上限*********************/

const manyLines = [
  'diff --git a/data.json b/data.json',
  '--- a/data.json',
  '+++ b/data.json',
  '@@ -1,1 +1,6000 @@',
  ' {',
  ...Array.from({ length: 6000 }, (_, index) => `+  "k${index}": ${index},`),
  ' }',
].join('\n');

const truncated = parseGitDiff(manyLines, { maxLines: 100 });
const renderedLines = truncated.hunks.reduce((total, hunk) => total + hunk.lines.length, 0);
assert.equal(truncated.truncated, true, '超出上限要标记截断');
assert.ok(renderedLines <= 100, `渲染行数必须被限制，实际 ${renderedLines}`);
assert.equal(truncated.adds, 6000, '统计仍要覆盖完整补丁');

const unlimited = parseGitDiff(manyLines, { maxLines: 10_000 });
assert.equal(unlimited.truncated, false);
assert.equal(unlimited.hunks[0].lines.length, 6002);

/***********************单行长度上限（压缩后的 JSON）*********************/

const hugeLine = `{"data":"${'x'.repeat(DIFF_LINE_DISPLAY_LIMIT * 4)}"}`;
const minified = parseGitDiff([
  'diff --git a/data.json b/data.json',
  '--- a/data.json',
  '+++ b/data.json',
  '@@ -1 +1 @@',
  `-${hugeLine}`,
  `+${hugeLine}`,
].join('\n'));

assert.equal(minified.clampedLines, 2, '两行超长内容都要计数');
assert.equal(minified.clampedLines > 0, true);
for (const line of minified.hunks[0].lines) {
  assert.equal(line.content.length, DIFF_LINE_DISPLAY_LIMIT + 1, '展示内容按上限截断并追加省略号');
  assert.ok(line.content.endsWith('…'));
}
assert.equal(minified.hunks[0].rawLines[1].length, hugeLine.length + 1, '拼接补丁用的原始行不能被截断');
assert.equal(minified.adds, 1);
assert.equal(minified.dels, 1);

/***********************空输入与纯文本兜底*********************/

assert.deepEqual(parseGitDiff(''), {
  headers: [],
  hunks: [],
  adds: 0,
  dels: 0,
  truncated: false,
  clampedLines: 0,
});

const plain = parseGitDiff('not a patch at all');
assert.equal(plain.hunks.length, 0);
assert.deepEqual(plain.headers, ['not a patch at all']);

/***********************默认上限不能太大*********************/

assert.ok(DIFF_RENDER_LINE_LIMIT > 0 && DIFF_RENDER_LINE_LIMIT <= 5000);
assert.ok(DIFF_LINE_DISPLAY_LIMIT > 0 && DIFF_LINE_DISPLAY_LIMIT <= 5000);

console.log('gitDiffParse tests passed');
