import assert from 'node:assert/strict';
import type { Project } from '../src/types.ts';
import {
  buildProjectSearchIndex, compactSearchText, projectSearchEntryMatches,
  projectSearchTerms, quickCommandScore, rankProjects,
} from '../src/utils/projectSearch.ts';

const gallery: Project = {
  id: 'web', type: 'node', name: 'demo_gallery_web', path: 'D:\\代码\\sample-app\\gallery',
  groupId: 'sh', tags: ['前端', '相册'], description: '图片管理', scripts: ['build:prod'],
  customCommands: [
    { id: 'deploy', name: '发布测试', command: 'echo confidential-example' },
    { id: 'lint', name: '检查代码', command: 'npm run lint' },
  ],
};
const projects: Project[] = [gallery, {
  id: 'api', name: 'demo_gallery_api', path: '/srv/sample_app', type: 'java',
  groupId: 'sd', tags: ['后端'], description: '服务端',
}];
const index = buildProjectSearchIndex(projects, [{ id: 'sh', name: '沙盒示例' }, { id: 'sd', name: '山洞示例' }]);
const web = index.get('web')!;
const queries: [string, string[]][] = [
  ['沙盒 前端', ['web']], ['山洞 后端', ['api']], ['沙盒 gallery', ['web']], ['sh gallery', ['web']],
  ['sd gallery', ['api']], ['shan gallery', ['api']], ['he gallery', ['web']],
  ['  demo\tWeB ', ['web']], ['sampleapp', ['web', 'api']], ['DE.MO-gallery_web', ['web']],
  ['shahe 相册 tupian', ['web']], ['daima/sampleapp QD', ['web']], ['dm build-prod', ['web']],
  ['沙盒 fbcs', ['web']], ['山洞 前端', []], ['沙盒 缺失词', []], ['confidential', []], ['---', []],
  ['   ', ['web', 'api']],
];
for (const [query, ids] of queries) {
  const terms = projectSearchTerms(query);
  assert.deepEqual(rankProjects(projects, index, terms).map(p => p.id), ids, query);
  assert.equal(projectSearchEntryMatches(web, terms), ids.includes('web'), query);
}

const body = compactSearchText(gallery.customCommands![0].command);
const commandScore = (query: string) => quickCommandScore(web, projectSearchTerms(query), '发布测试', body);
assert(Number.isFinite(commandScore('SH confidential')));
assert(Number.isFinite(commandScore('相册 fbcs')));
assert(commandScore('发布测试') < commandScore('发布'));
assert(commandScore('发布') < commandScore('confidential'));
assert.equal(commandScore('沙盒'), Infinity);
assert.equal(commandScore('检查 发布'), Infinity);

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
