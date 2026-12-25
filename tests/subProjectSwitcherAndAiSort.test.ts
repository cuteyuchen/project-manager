import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import type { Project, WorkspaceTab } from '../src/types.ts';
import { useNavMemoryStore } from '../src/stores/navMemory.ts';
import { formatProjectDisplayName } from '../src/utils/projectDisplayName.ts';
import { setActivePinia, createPinia } from 'pinia';

const root = process.cwd();
const read = (file: string) => readFileSync(resolve(root, file), 'utf8');

const subSwitcher = read('src/components/dashboard/SubProjectSwitcher.vue');
const panel = read('src/components/dashboard/ProjectManagementPanel.vue');
const settingsView = read('src/views/Settings.vue');
const navMemorySource = read('src/stores/navMemory.ts');

/***********************1. 快捷切换项目的名称和横向滚动*********************/
assert.equal(formatProjectDisplayName('backend'), 'backend');
assert.equal(formatProjectDisplayName('abcdefghijklmnop'), 'abcdefghijklmnop');
assert.equal(formatProjectDisplayName('abcdefghijklmnopq'), 'abcdefghijklmnop…');
assert.equal(formatProjectDisplayName('测'.repeat(17)), `${'测'.repeat(16)}…`);
assert.equal(formatProjectDisplayName(`${'测'.repeat(15)}🚀子项目`), `${'测'.repeat(15)}🚀…`, '截断时不能切断一个字符的代理对');

assert(/height:\s*28px/.test(subSwitcher), '胶囊高度应增加到至少 28px');
for (const name of ['rootProject.name', 'chip.project.name']) {
  assert(subSwitcher.includes(`formatProjectDisplayName(${name})`));
  assert(subSwitcher.includes(`:title="${name}"`), '胶囊悬浮应显示完整项目名称');
}
assert(!/\.sub-project-chip-branch-name\s*\{[^}]*text-overflow:\s*ellipsis/s.test(subSwitcher), '分支名称不应使用省略号截断');
assert.match(subSwitcher, /\.sub-project-chips\s*\{[^}]*flex-wrap:\s*nowrap;[^}]*width:\s*max-content;/, '子项目应放在同一行');
assert.match(subSwitcher, /\.sub-project-scroll-viewport\s*\{[^}]*overflow-x:\s*auto;[^}]*scrollbar-width:\s*none;/, '滚动容器应隐藏原生滚动条');
assert.match(subSwitcher, /\.sub-project-scroll-viewport::-webkit-scrollbar\s*\{[^}]*display:\s*none;/, 'WebView 也应隐藏原生滚动条');
assert.match(subSwitcher, /hasOverflow\.value = width > switcher\.clientWidth/, '箭头只应在胶囊放不下时出现');
assert.match(subSwitcher, /v-if="hasOverflow"[^>]*:disabled="!canScrollLeft"[^>]*scrollByPage\(-1\)/);
assert.match(subSwitcher, /v-if="hasOverflow"[^>]*:disabled="!canScrollRight"[^>]*scrollByPage\(1\)/);
assert(subSwitcher.includes('@wheel="scrollProjects"'), '鼠标滚轮应能浏览横向超出的项目');
assert.match(subSwitcher, /querySelector<HTMLElement>\('\.sub-project-chip\.is-active'\)\s*\?\.scrollIntoView/, '切换项目后应滚到选中项');

/***********************2. 切换项目记住每个项目上次选中的菜单*********************/
// Mock localStorage
const storageMock: Record<string, string> = {};
(globalThis as any).localStorage = {
  getItem: (key: string) => storageMock[key] ?? null,
  setItem: (key: string, value: string) => { storageMock[key] = value; },
  removeItem: (key: string) => { delete storageMock[key]; },
  clear: () => { Object.keys(storageMock).forEach(k => delete storageMock[k]); },
};

setActivePinia(createPinia());
const navMemory = useNavMemoryStore();

// 记忆读写与持久化验证
navMemory.rememberLeafTab('project-a', 'git');
assert.equal(navMemory.getLeafTab('project-a'), 'git', '应能读取 project-a 记住的 git 页签');
assert(storageMock['pm:workspace_leaf_tab']?.includes('"project-a":"git"'), '应同步持久化到 localStorage');

navMemory.rememberLeafTab('project-b', 'console');
assert.equal(navMemory.getLeafTab('project-b'), 'console', '应能读取 project-b 记住的 console 页签');

// 验证 ProjectManagementPanel 中切换项目优先使用目标项目的 rememberedTab
assert(
  /preferredTab = projectChanged\s*\?\s*rememberedTab\s*:\s*\(firstActivation\s*\?\s*\(props\.initialTab\s*\?\?\s*rememberedTab\)\s*:\s*activeTab\.value\)/.test(panel),
  '切换项目时应恢复目标项目自身的 rememberedTab，而不是继承上一项目的 activeTab',
);

/***********************3. 设置中 AI 生成提交信息的拖拽排序模型*********************/
// 校验 dragover 设置 dropEffect = 'move'
assert(
  /onModelDragOver[\s\S]*?e\.dataTransfer\.dropEffect\s*=\s*'move'/.test(settingsView),
  '单渠道模型 dragover 必须设置 dropEffect = move 允许放置',
);
assert(
  /onChannelDragOver[\s\S]*?e\.dataTransfer\.dropEffect\s*=\s*'move'/.test(settingsView),
  '多渠道列表 dragover 必须设置 dropEffect = move 允许放置',
);

// 校验 drop 逻辑与状态重置
assert(/moveAiModelSlot/.test(settingsView), '应提供移动模型顺序的函数');
assert(/moveAiChannelSlot/.test(settingsView), '应提供移动渠道顺序的函数');

// 校验防止子元素阻挡拖放的样式与手柄样式
assert(/\.drag-handle\s*\{[^}]*cursor:\s*grab/s.test(settingsView), '拖拽手柄应设置 grab 光标');
assert(/\.drag-handle\s*\*\s*\{[^}]*pointer-events:\s*none/s.test(settingsView), '拖拽手柄内部图标应禁止 pointer-events 避免拦截');
assert(
  /is-dragging-models[\s\S]*?pointer-events:\s*none/.test(settingsView),
  '拖拽中应屏蔽输入框 pointer-events，防止拦截 drop 事件或触发输入框文本拖入',
);

console.log('All subProjectSwitcherAndAiSort tests passed!');
