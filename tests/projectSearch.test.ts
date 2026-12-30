import assert from 'node:assert/strict';
import type { Project } from '../src/types.ts';
import { buildJavaPresetCommands, getProjectCommandKey } from '../src/utils/projectCommands.ts';
import {
  buildProjectSearchIndex, compactSearchText, projectSearchEntryMatches,
  projectSearchTerms, quickCommandScore, rankProjects,
} from '../src/utils/projectSearch.ts';

const gallery: Project = {
  id: 'web', type: 'node', name: 'demo_gallery_web', path: 'D:\\代码\\sample-app\\gallery',
  groupId: 'sh', tags: ['前端', '相册'], description: '图片管理', scripts: ['build:prod'],
  memo: 'secret-memo-only',
  gitRemoteUrl: 'https://git.internal.example/secret-org/gallery.git',
  frontendEnvGroups: [{
    id: 'env-1', name: '生产环境', filePath: '.env.production',
    entries: [{ key: 'API_SECRET_TOKEN', value: 'top-secret' }],
  }],
  customCommands: [
    { id: 'deploy', name: '发布测试', command: 'echo confidential-example' },
    { id: 'lint', name: '检查代码', command: 'npm run lint' },
    { id: 'install', name: 'Install Dependencies', command: 'npm install', builtinId: 'install_dependencies' },
    { id: 'dup-name', name: 'build:prod', command: 'echo custom-build-body' },
  ],
};
const projects: Project[] = [gallery, {
  id: 'api', name: 'demo_gallery_api', path: '/srv/sample_app', type: 'java',
  groupId: 'sd', tags: ['后端'], description: '服务端',
  // 非 Node 项目的残留 scripts 不应进入索引。
  scripts: ['stray-script'],
}];
const index = buildProjectSearchIndex(projects, [{ id: 'sh', name: '沙盒示例' }, { id: 'sd', name: '山洞示例' }]);
const web = index.get('web')!;
const queries: [string, string[]][] = [
  ['沙盒 前端', ['web']], ['山洞 后端', ['api']], ['沙盒 gallery', ['web']], ['sh gallery', ['web']],
  ['sd gallery', ['api']], ['shan gallery', ['api']], ['he gallery', ['web']],
  ['  demo\tWeB ', ['web']], ['sampleapp', ['web', 'api']], ['DE.MO-gallery_web', ['web']],
  ['shahe 相册 tupian', ['web']], ['daima/sampleapp QD', ['web']], ['dm build-prod', ['web']],
  ['沙盒 fbcs', ['web']], ['山洞 前端', []], ['沙盒 缺失词', []], ['confidential', []], ['---', []],
  ['   -   ', []], ['   ', ['web', 'api']],
  // 带空格的常见分隔符不应破坏多词匹配。
  ['沙盒 - gallery', ['web']], ['沙盒 / gallery', ['web']], ['demo · gallery', ['web', 'api']], ['demo · web', ['web']],
  // 内置 install_dependencies 支持中英文及界面别名「Install Deps」。
  ['安装依赖', ['web']], ['azyl', ['web']], ['install deps', ['web']],
  // 隐私/隔离字段不得命中项目搜索。
  ['secret-memo-only', []], ['secret-org', []], ['API_SECRET_TOKEN', []], ['stray-script', []],
];
for (const [query, ids] of queries) {
  const terms = projectSearchTerms(query);
  assert.deepEqual(rankProjects(projects, index, terms).map(p => p.id), ids, query);
  assert.equal(projectSearchEntryMatches(web, terms), ids.includes('web'), query);
}

const body = compactSearchText(gallery.customCommands![0].command);
const deployKey = getProjectCommandKey('custom', 'deploy');
const commandScore = (query: string) => quickCommandScore(web, projectSearchTerms(query), deployKey, body);
assert(Number.isFinite(commandScore('SH confidential')));
assert(Number.isFinite(commandScore('相册 fbcs')));
assert(commandScore('发布测试') < commandScore('发布'));
assert(commandScore('发布') < commandScore('confidential'));
assert.equal(commandScore('沙盒'), Infinity);
assert.equal(commandScore('检查 发布'), Infinity);
// 同名 script 与 custom command 使用独立 key 互不覆盖。
assert(Number.isFinite(quickCommandScore(
  web,
  projectSearchTerms('custom-build-body'),
  getProjectCommandKey('custom', 'dup-name'),
  compactSearchText('echo custom-build-body'),
)));
assert.equal(quickCommandScore(
  web,
  projectSearchTerms('custom-build-body'),
  getProjectCommandKey('script', 'build:prod'),
  '',
), Infinity);

// ü / v 全拼兼容（绿色/旅游/略阳/法律/女性），且不影响 ju/qu/xu/yu。
const umlautProjects: Project[] = [
  { id: 'green', type: 'node', name: '绿色能源', path: '/srv/green', description: '水利：旅游与略阳县服务', tags: ['法律服务', '女性健康'] },
  { id: 'resident', type: 'node', name: '居住区域', path: '/srv/resident' },
];
const umlautIndex = buildProjectSearchIndex(umlautProjects, []);
for (const q of ['lvse', 'lüse', 'lvyou', 'lveyang', 'falv', 'nvxing', '水利山洪', '水利:旅游']) {
  const expected = q === '水利山洪' ? [] : ['green'];
  assert.deepEqual(rankProjects(umlautProjects, umlautIndex, projectSearchTerms(q)).map(p => p.id), expected, q);
}
assert.deepEqual(rankProjects(umlautProjects, umlautIndex, projectSearchTerms('juzhu quyu')).map(p => p.id), ['resident']);

// 真实 buildJavaPresetCommands 数据：支持中英文显示名与拼音首字母，但内部 key（java_run 等）不污染「java」搜索。
let nextCmdId = 1;
const orderService: Project = {
  id: 'order',
  type: 'java',
  buildTool: 'maven',
  name: 'order-service',
  path: '/srv/order-service',
  customCommands: buildJavaPresetCommands('maven', false, false, () => `java-cmd-${nextCmdId++}`),
};
const orderIndex = buildProjectSearchIndex([orderService], []);
const orderEntry = orderIndex.get('order')!;
assert.deepEqual(rankProjects([orderService], orderIndex, projectSearchTerms('java')), [], '内部 key java_* 不得误命中不含 java 的项目');
assert.deepEqual(rankProjects([orderService], orderIndex, projectSearchTerms('java_run')), [], '内部 key java_run 不得进入搜索索引');
assert.deepEqual(rankProjects([orderService], orderIndex, projectSearchTerms('启动服务')).map(p => p.id), ['order']);
assert.deepEqual(rankProjects([orderService], orderIndex, projectSearchTerms('qdfw')).map(p => p.id), ['order']);
assert.deepEqual(rankProjects([orderService], orderIndex, projectSearchTerms('run service')).map(p => p.id), ['order']);
assert.deepEqual(rankProjects([orderService], orderIndex, projectSearchTerms('打包跳过测试')).map(p => p.id), ['order']);
assert.deepEqual(rankProjects([orderService], orderIndex, projectSearchTerms('dbtgcs')).map(p => p.id), ['order']);
assert.deepEqual(rankProjects([orderService], orderIndex, projectSearchTerms('运行测试')).map(p => p.id), ['order']);
for (const cmd of orderService.customCommands!) {
  const key = getProjectCommandKey('custom', cmd.id);
  assert.equal(
    quickCommandScore(orderEntry, projectSearchTerms('java'), key, compactSearchText(cmd.command)),
    Infinity,
    `搜 java 不应把内置命令 ${cmd.builtinId} 刷屏命中`,
  );
}
const javaRunCmd = orderService.customCommands!.find(c => c.builtinId === 'java_run')!;
const javaTestCmd = orderService.customCommands!.find(c => c.builtinId === 'java_test')!;
assert(Number.isFinite(quickCommandScore(
  orderEntry,
  projectSearchTerms('order qdfw'),
  getProjectCommandKey('custom', javaRunCmd.id),
  compactSearchText(javaRunCmd.command),
)));
assert.equal(quickCommandScore(
  orderEntry,
  projectSearchTerms('run test'),
  getProjectCommandKey('custom', javaRunCmd.id),
  compactSearchText(javaRunCmd.command),
), Infinity, '搜 run test 不得借用兄弟命令 Run Tests 误命中 Run Service');
assert(Number.isFinite(quickCommandScore(
  orderEntry,
  projectSearchTerms('run test'),
  getProjectCommandKey('custom', javaTestCmd.id),
  compactSearchText(javaTestCmd.command),
)));

const cases: Partial<Project>[] = [
  { name: 'web' }, { name: 'web-app' }, { name: 'app-web' }, { tags: ['web'] },
  { path: '/srv/web' }, { name: '文二部' }, { description: 'web' }, { scripts: ['web'] },
];
const ranked = cases.map((props, i): Project => ({
  id: String(i), name: 'app', path: '/srv/app', type: 'node', ...props,
})).reverse();
const sorted = rankProjects(ranked, buildProjectSearchIndex(ranked, []), projectSearchTerms('web'));
assert.deepEqual(sorted.map(p => p.id), ['0', '1', '2', '3', '4', '5', '6', '7']);
assert.equal(ranked[0].id, '7', '搜索不能改写用户排序');
const similar = ['sample-app-web', 'sample_app', 'sample.app'].map((name, i) => ({ ...gallery, name, id: String(i) }));
const result = rankProjects(similar, buildProjectSearchIndex(similar, []), projectSearchTerms('sample app'));
assert.deepEqual(result.map(p => p.id), ['1', '2', '0']);
console.log('projectSearch tests passed');
