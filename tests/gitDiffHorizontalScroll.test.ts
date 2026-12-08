import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const css = readFileSync(resolve(process.cwd(), 'src/styles/git-ui.css'), 'utf8');
const view = readFileSync(resolve(process.cwd(), 'src/components/git/GitDiffView.vue'), 'utf8');

function rule(selector: string): string {
  const index = css.indexOf(`${selector} {`);
  assert(index >= 0, `未找到样式规则 ${selector}`);
  const end = css.indexOf('}', index);
  return css.slice(index, end + 1);
}

const body = rule('.git-module .git-diff-body');
const hunks = rule('.git-module .git-diff-hunks');
const hunk = rule('.git-module .git-diff-hunk');
const actions = rule('.git-module .git-diff-hunk-actions');

/***********************diff 长行必须能横向滚动*********************/

assert.match(body, /overflow:\s*auto/, 'diff 容器负责横向 + 纵向滚动');
assert.match(
  hunks,
  /width:\s*max-content/,
  'hunk 容器必须按最长行撑开，否则长行被裁掉且 .git-diff-body 的 scrollWidth 等于 clientWidth（无法横向滚动）',
);
assert.match(hunks, /min-width:\s*100%/, '短行时 hunk 容器仍需填满可视宽度');
assert.match(
  view,
  /<div v-else class="git-diff-hunks">[\s\S]*?v-for="\(hunk, hunkIndex\) in parsedHunks"[\s\S]*?class="git-diff-hunk"/,
  '所有 hunk 必须包在统一的 .git-diff-hunks 里，才能等宽并共用同一条横向滚动条',
);
assert.equal(
  /overflow:\s*hidden/.test(hunk),
  false,
  'hunk 不能用 overflow: hidden：它会裁掉长行，容器也就没有可横向滚动的溢出宽度',
);
assert.match(
  hunk,
  /overflow:\s*clip/,
  'hunk 用 clip 只裁圆角，同时不建立滚动容器，header 操作区才能相对 body 做 sticky',
);

/***********************横向滚动后 hunk 操作按钮仍可用*********************/

assert.match(actions, /position:\s*sticky/, '长行撑宽后暂存/丢弃按钮必须吸附在可视区右侧');
assert.match(actions, /right:\s*0/, 'sticky 偏移必须贴右');

console.log('git diff horizontal scroll tests passed');
