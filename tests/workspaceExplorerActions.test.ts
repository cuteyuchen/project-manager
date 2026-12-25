import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const read = (file: string) => readFileSync(resolve(process.cwd(), file), 'utf8');
const explorer = read('src/components/dashboard/WorkspaceProjectExplorer.vue');
const node = read('src/components/dashboard/ProjectExplorerNode.vue');

/***********************项目操作共用菜单*********************/
assert(node.includes('@contextmenu.stop.prevent="showProjectMenu($event)"'));
assert(node.includes('@click.stop="showProjectMenu($event, \'more\')"'));
assert.match(
  node,
  /function showProjectMenu[\s\S]*?kind: 'project',\s*project,\s*relativePath: '',\s*name: project\.name,\s*isDirectory: true/,
  '项目菜单的目标路径应为项目根目录',
);
assert.equal(explorer.match(/class="workspace-context-menu\b/g)?.length, 1, '所有触发入口应共用一个菜单浮层');
assert(!node.includes('explorer-action-menu'), '树节点不应持有第二个菜单浮层');
assert(explorer.includes("contextMenu.value?.payload.buttonMenu?.anchor === anchor"), '再次点击同一菜单按钮应收起');
assert(explorer.includes("createItem('file')"), '项目上下文菜单应调用统一的新建文件逻辑');
assert(explorer.includes("createItem('directory')"), '项目上下文菜单应调用统一的新建文件夹逻辑');
assert.match(explorer, /const relativePath = joinWorkspacePath\(menuTargetDirectory\(payload\), name\)/, '创建内容应复用目标目录解析');

for (const action of ['git', 'terminal', 'editor', 'folder', 'edit', 'scan', 'pin', 'delete']) {
  assert(explorer.includes(`handleContextProjectAction('${action}')`), `项目菜单缺少 ${action}`);
}
assert.match(node, /@container \(max-width: 340px\)[\s\S]*\.explorer-action-secondary[\s\S]*display: none/, '窄 Explorer 可隐藏次要 inline action');

/***********************快捷命令和文件夹操作分流*********************/
assert.match(node, /if \(command\) emitProjectAction\(command\);\s*else showProjectMenu\(event, 'commands'\)/);
assert.match(explorer, /v-for="[^"]* in menuQuickCommands"[\s\S]*?@click="handleContextProjectAction\(command\)"/);
assert(explorer.includes("contextMenu.payload.buttonMenu?.trigger !== 'commands'"), '快捷命令菜单只展示可运行命令');
assert.match(explorer, /if \(typeof action === 'object'\) \{[\s\S]*stopProject\(project, action\.id, action\.type\)[\s\S]*runProject\(project, action\.id\)[\s\S]*runCustomCommand\(project, action\.id\);[\s\S]*?return;/);
assert.match(explorer, /if \(action === 'folder'\) await openFolder\(\)/, '文件夹必须由明确的文件夹动作打开');

/***********************行内操作保持目录展开状态*********************/
const actionHandler = explorer.slice(explorer.indexOf('async function handleProjectAction('), explorer.indexOf('async function handleContextProjectAction('));
assert.match(actionHandler, /if \(action === 'git'\) \{\s*selectProject\(project\);\s*projectStore\.requestRightTab\('git', project\.id\)/);
assert.doesNotMatch(actionHandler, /expandTargetAncestors|setExplorerExpanded|selectProject\(project, true\)/, '运行命令和切换 Git 面板应保留原来的目录展开状态');
assert.doesNotMatch(explorer, /watch\(\(\) => props\.selectedProjectId,/, '右侧活动项目变化不应自动展开目录');
assert.match(explorer, /function selectProject\(project: Project, expandTree = false\)[\s\S]*?if \(expandTree && project\.id !== props\.selectedProjectId\) expandTargetAncestors\(project\.id\)/);
assert.match(explorer, /@select-project="selectProject\(\$event, true\)"/, '点项目行仍可以打开项目');
assert.match(node, /class="explorer-chevron"[\s\S]*?@click\.stop="toggle"/, '展开按钮仍应显式控制项目目录');

assert.match(explorer, /async function openFile[\s\S]*try \{[\s\S]*api\.openPath/, 'binary openPath 必须位于本地 try/catch 内');
assert.match(explorer, /async function revealItem[\s\S]*try \{[\s\S]*api\.revealInFolder/, 'Explorer reveal 失败必须本地处理');
assert.match(explorer, /async function externalOpen[\s\S]*try \{[\s\S]*api\.openPath/, 'Explorer 外部打开失败必须本地处理');
assert.match(explorer, /async function copyPath[\s\S]*try \{[\s\S]*navigator\.clipboard/, '复制路径失败必须本地处理');
assert.match(explorer, /async function trashItem[\s\S]*try \{[\s\S]*workspaceTrashMode/, '删除模式读取失败必须本地处理');
assert.match(explorer, /fileKind\(contextMenu\.payload\.relativePath\) !== 'binary'/, 'binary 文件不可显示轻量编辑器动作');

console.log('workspace explorer action tests passed');
