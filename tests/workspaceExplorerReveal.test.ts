import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { explorerVisibilityForPath, isExplorerEntryVisible } from '../src/utils/explorerVisibility';

const read = (file: string) => readFileSync(resolve(process.cwd(), file), 'utf8');

/***********************打开文件后左侧文件树必须定位*********************/

const editor = read('src/components/dashboard/WorkspaceEditor.vue');
const explorer = read('src/components/dashboard/WorkspaceProjectExplorer.vue');
const fileNode = read('src/components/dashboard/FileTreeNode.vue');
const gitStatus = read('src/components/git/GitStatusPanel.vue');

assert.match(
  editor,
  /function revealActiveDocument\(\)[\s\S]*?activeDocument\.value[\s\S]*?requestExplorerReveal\(props\.project\.id, document\.relativePath\)/,
  '编辑器必须以「当前文档」为统一信号发起资源管理器定位，覆盖所有打开入口',
);
assert.match(
  editor,
  /onActivated\(\(\) => \{[\s\S]*?revealActiveDocument\(\)/,
  '打开/切回编辑器页签时必须立即定位当前文件',
);
assert.match(
  editor,
  /watch\(\s*\(\) => activeDocument\.value\?\.relativePath \|\| ''[\s\S]*?revealActiveDocument\(\)/,
  '编辑器内切换文档（含标签页切换）时必须重新定位',
);
assert.match(
  editor,
  /if \(!path \|\| !editorActive\.value\) return;/,
  'KeepAlive 缓存在后台的编辑器不应抢文件树，等激活后再定位',
);
assert.match(
  gitStatus,
  /requestRightTab\('editor', props\.project\.id\);[\s\S]*?requestExplorerReveal\(props\.project\.id, file\.path\)/,
  'Git 变更列表双击打开文件时也必须请求定位（同一文件重复打开时 activePath 不变）',
);

/***********************定位逻辑必须能命中文件行*********************/

assert.match(
  explorer,
  /querySelector<HTMLElement>\('\.explorer-file-row\.is-selected'\)/,
  '定位只能命中文件行；.explorer-row.is-selected 会先命中项目行导致滚到项目头部',
);
assert.equal(
  explorer.includes("querySelector<HTMLElement>('.explorer-row.is-selected')"),
  false,
  '不能再用宽泛的 .explorer-row.is-selected 选择器',
);
assert.match(
  explorer,
  /await nextTick\(\);[\s\S]{0,160}?querySelector<HTMLElement>\('\.explorer-file-row\.is-selected'\)/,
  '首次查询前必须等一次渲染，否则会先命中上一次选中、尚未移除 is-selected 的旧行',
);
assert.match(explorer, /function ensureRevealVisibility\(/, '隐藏目录/依赖目录中的文件需要自动打开显示开关');
assert.match(explorer, /async function applyExplorerReveal[\s\S]*?expandPathForReveal\(projectId, relativePath\)/, '显式定位文件时仍应展开文件所在路径');
assert.match(explorer, /explorerVisibilityForPath\(relativePath\)/, '定位前应按目标路径计算需要的显示开关');
assert.match(explorer, /relativePathUnder\(parent\.path, child\.path\)/, '嵌套子项目需要逐级展开父项目中的物理目录');
assert.match(explorer, /function consumePendingReveal\(\)[\s\S]*?applyExplorerReveal/, '挂载后应消费尚未处理的定位请求');
assert.match(explorer, /container\.scrollTop \+= offset - container\.clientHeight \/ 2/, '定位应滚动到树容器内并居中，而不是整页 scrollIntoView');
assert.match(fileNode, /return pathsEqual\(key\.slice\(separator \+ 1\), props\.relativePath\);/, '选中比较使用平台路径规则，避免大小写差异导致定位高亮丢失');

/***********************显示过滤规则与定位保持一致*********************/

const visible = { showHidden: false, showHeavy: false };

assert.equal(isExplorerEntryVisible({ name: 'src', isDirectory: true }, visible), true);
assert.equal(isExplorerEntryVisible({ name: 'node_modules', isDirectory: true }, visible), false);
assert.equal(isExplorerEntryVisible({ name: '.github', isDirectory: true }, visible), false);
assert.equal(isExplorerEntryVisible({ name: '.env', isDirectory: false }, visible), true, '常见配置文件默认可见');
assert.equal(isExplorerEntryVisible({ name: '.git', isDirectory: true }, { showHidden: true, showHeavy: true }), false, '.git 永远不展示');
assert.equal(
  isExplorerEntryVisible({ name: 'node_modules', isDirectory: true }, { showHidden: false, showHeavy: true }),
  true,
  '打开「显示依赖/构建目录」后 node_modules 可见',
);

assert.deepEqual(explorerVisibilityForPath('src/components/App.vue'), { showHidden: false, showHeavy: false });
assert.deepEqual(explorerVisibilityForPath('.github/workflows/ci.yml'), { showHidden: true, showHeavy: false });
assert.deepEqual(explorerVisibilityForPath('node_modules/vue/index.js'), { showHidden: false, showHeavy: true });
assert.deepEqual(explorerVisibilityForPath('.next/cache/a.json'), { showHidden: false, showHeavy: true });
assert.deepEqual(
  explorerVisibilityForPath('.config/node_modules/a.json'),
  { showHidden: true, showHeavy: true },
  '隐藏目录与重目录混合路径需要同时打开两个开关',
);
assert.deepEqual(
  explorerVisibilityForPath('.github'),
  { showHidden: false, showHeavy: false },
  '目标自身是目录时，自身不参与祖先目录过滤',
);

console.log('workspace explorer reveal tests passed');
