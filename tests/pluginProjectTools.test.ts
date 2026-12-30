import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import vm from 'node:vm';
import { createPinia, setActivePinia } from 'pinia';
import type { CustomCommand } from '../src/types.ts';
import { handleMcp, type Permissions } from '../src/mcp/protocol.ts';
import { getProjectCommandRunId } from '../src/utils/projectCommands.ts';

// 单一来源校验：protocol.ts 不得引用 ztools/plugin.json（ZTools-plugins CI 中不存在 ztools/ 子目录），
// 且 src/mcp/toolSchemas.json 与 utools/ztools manifest 的 tools 定义必须完全一致。
const sharedSchemas = JSON.parse(readFileSync('src/mcp/toolSchemas.json', 'utf8')).tools;
const protocolSource = readFileSync('src/mcp/protocol.ts', 'utf8');
assert.ok(!protocolSource.includes('ztools/plugin.json'), 'protocol.ts 不应直接依赖 ztools/plugin.json');
assert.deepEqual(JSON.parse(readFileSync('utools/plugin.json', 'utf8')).tools, sharedSchemas, 'utools/plugin.json tools 须与 toolSchemas.json 一致');
assert.deepEqual(JSON.parse(readFileSync('ztools/plugin.json', 'utf8')).tools, sharedSchemas, 'ztools/plugin.json tools 须与 toolSchemas.json 一致');
assert.equal(sharedSchemas.project_group.inputSchema.properties.action.type, 'string');
assert.equal(sharedSchemas.project_command.inputSchema.properties.action.type, 'string');
assert.equal(sharedSchemas.project_command.inputSchema.properties.quickCommands.items.properties.type.type, 'string');
assert.equal(sharedSchemas.project_batch.inputSchema.properties.operations.items.properties.tool.type, 'string');

for (const platform of ['utools', 'ztools'] as const) {
  const root = mkdtempSync(join(tmpdir(), 'project-manager-mcp-'));
  const config = join(root, 'data.json');
  const web = join(root, '前端 app');
  const java = join(web, 'server');
  const manifest = JSON.parse(readFileSync(`${platform}/plugin.json`, 'utf8'));
  const handlers = new Map<string, (input: unknown) => Promise<unknown>>();
  const host = {
    getPath: (key: string) => { assert.equal(key, 'userData'); return root; },
    registerTool(name: string, handler: (input: unknown) => Promise<unknown>) {
      assert.ok(manifest.tools[name]?.inputSchema, `未声明工具 ${name}`);
      handlers.set(name, handler);
    },
  };
  async function call(tool: string, input: unknown = {}) {
    const result = structuredClone(await handlers.get(tool)!(input));
    assert.ok(result && typeof result === 'object' && 'ok' in result && typeof result.ok === 'boolean');
    return result as Record<string, unknown>;
  }
  const saved = () => JSON.parse(readFileSync(config, 'utf8'));

  try {
    mkdirSync(java, { recursive: true });
    writeFileSync(join(web, 'package.json'), JSON.stringify({ name: 'web-app', scripts: { dev: 'vite' } }));
    writeFileSync(join(java, 'pom.xml'), '<project/>');
    writeFileSync(config, JSON.stringify({ projects: [], settings: {}, customNodes: [] }));
    const storage = new Map<string, string>();
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
    } });
    Object.defineProperty(globalThis, 'window', { configurable: true, value: {
      __TAURI_INTERNALS__: { metadata: { currentWindow: { label: 'main' } } },
      [platform]: host, matchMedia: () => ({ matches: false, addEventListener() {} }),
      setTimeout, clearTimeout,
    } });
    vm.runInNewContext(readFileSync(`${platform}/preload.js`, 'utf8'), {
      require: createRequire(import.meta.url), process, Buffer, URL, console, setTimeout, clearTimeout,
      setInterval, clearInterval, window, [platform]: host, TextDecoder,
    });
    // 模块加载时适配器会立即访问 window，须先初始化隔离宿主，再加载依赖它的 store。
    // tsx 没有 Vite 的 VITE_TARGET，在 Node 中切换到插件实际使用的适配器。
    const { api } = await import('../src/api/index.ts');
    const { UToolsAdapter } = await import('../src/api/adapters/utools.ts');
    Object.setPrototypeOf(api, UToolsAdapter.prototype);
    const { registerProjectTools } = await import('../src/mcp/projectTools.ts');
    const { loadData } = await import('../src/utils/persistence.ts');
    const { useProjectStore } = await import('../src/stores/project.ts');
    const { useWorkspaceEditorStore } = await import('../src/stores/workspaceEditor.ts');
    Object.defineProperty(globalThis, 'document', { configurable: true, value: {
      documentElement: { dataset: {}, classList: { add() {}, remove() {} } },
    } });
    setActivePinia(createPinia());
    const store = useProjectStore();
    // 宿主可以在首页初始化完成之前发来首个请求。
    const ready = loadData().then(result => { assert.equal(result.state, 'ready'); });
    registerProjectTools(window, ready);
    assert.deepEqual((await call('project_list')).projects, []);
    if (platform === 'utools') {
      const read = { read: true, write: false };
      const write = { read: false, write: true };
      const both = { read: true, write: true };
      const rpc = async (method: string, params: object, permissions: Permissions) => {
        const reply = await handleMcp(JSON.stringify({ jsonrpc: '2.0', id: 0, method, params }), permissions, handlers);
        assert.equal(reply.status, 200);
        const data = JSON.parse(JSON.stringify(reply.body));
        assert.equal(data.id, 0);
        return data;
      };
      const tools = async (permissions: Permissions) => (await rpc('tools/list', {}, permissions)).result.tools;
      const invoke = (name: string, args: object, permissions: Permissions) => rpc('tools/call', { name, arguments: args }, permissions);
      assert.equal((await handleMcp('{', both, handlers)).status, 400);
      assert.equal((await rpc('initialize', { protocolVersion: '2025-06-18' }, read)).result.protocolVersion, '2025-06-18');
      assert.equal((await rpc('initialize', { protocolVersion: 'other' }, read)).result.protocolVersion, '2025-11-25');
      assert.deepEqual((await rpc('ping', {}, read)).result, {});
      assert.equal((await rpc('unknown', {}, read)).error.code, -32601);
      assert.equal((await invoke('constructor', {}, both)).error.code, -32602);
      assert.deepEqual(await tools({ read: false, write: false }), []);
      assert.deepEqual((await tools(both)).map((tool: { name: string }) => tool.name).sort(), [...handlers.keys()].sort());
      const readonly = await tools(read);
      assert.deepEqual(readonly.map((tool: { name: string }) => tool.name).sort(), ['project_command', 'project_get', 'project_group', 'project_list']);
      assert.deepEqual(readonly.find((tool: { name: string }) => tool.name === 'project_command').inputSchema.properties.action.enum, ['list']);
      const add = { name: 'project_add', arguments: { path: web } };
      const notification = { jsonrpc: '2.0', method: 'tools/call', params: add };
      assert.deepEqual(await handleMcp(JSON.stringify(notification), both, handlers), { status: 202 });
      assert.equal((await invoke(add.name, add.arguments, read)).error.code, -32602);
      assert.equal((await invoke('project_group', { action: 'add', name: '拒绝' }, read)).error.code, -32602);
      assert.equal((await invoke('project_list', {}, write)).error.code, -32602);
      const create = { tool: add.name, arguments: add.arguments };
      const query = { tool: 'project_group', arguments: { action: 'list' } };
      assert.equal((await invoke('project_batch', { operations: [create, query] }, write)).error.code, -32602);
      assert.deepEqual(store.projects, []);
      const receipt = JSON.parse((await invoke('project_batch', { operations: [create] }, write)).result.content[0].text);
      assert.deepEqual(receipt, { ok: true, results: [{ id: saved().projects[0].id }] });
      const id = receipt.results[0].id;
      assert.equal((await invoke('project_get', { id }, write)).error.code, -32602);
      assert.equal(JSON.parse((await invoke('project_get', { id }, read)).result.content[0].text).path, web);
      assert.equal((await invoke('project_command', { id, action: 'list' }, write)).error.code, -32602);
      assert.equal((await invoke('project_remove', { id }, write)).result.isError, false);
      assert.equal((await invoke('project_get', { id }, read)).result.isError, true);
      assert.deepEqual(saved().projects, []);
    }
    const group = await call('project_group', { action: 'add', name: '应用' });
    assert.ok(group.id);
    assert.equal((await call('project_group', { action: 'rename', id: group.id, name: '工作' })).name, '工作');
    assert.deepEqual((await call('project_group', { action: 'list' })).groups, [{ id: group.id, name: '工作' }]);
    for (const path of ['relative', join(root, 'missing'), join(web, 'package.json')]) {
      assert.equal((await call('project_add', { path })).ok, false);
    }
    const [added, duplicate] = await Promise.all([
      call('project_add', { path: web + '/', groupId: group.id, tags: [' ui ', 'ui'], pinned: true }),
      call('project_add', { path: web }),
    ]);
    assert.equal(added.name, 'web-app');
    assert.equal(added.path, web, '应规范化去掉非根目录的尾部路径分隔符');
    assert.equal(added.pinned, true);
    assert.equal(duplicate.ok, false);
    const id = added.id;
    assert.deepEqual(saved().projects[0].tags, ['ui']);
    const child = await call('project_add', { parentId: id, path: java });
    assert.equal(child.type, 'java');
    assert.equal((await call('project_get', { id: child.id })).buildTool, 'maven');
    assert.equal((await call('project_update', { id, parentId: child.id })).ok, false);
    assert.equal((await call('project_update', { id, path: java })).ok, false);
    assert.equal((await call('project_update', { id, name: '不可覆盖', groupId: 'missing' })).ok, false);
    assert.equal((await call('project_update', { id, customCommands: [] })).ok, false);
    assert.equal((await call('project_get', { id })).name, 'web-app');
    const beforeScan = store.scanFrontendEnvForProject(id);
    store.updateProject({ ...store.projects.find(p => p.id === id)!, memo: 'private memo' });
    store.projects.reverse();
    await beforeScan;
    assert.equal(store.projects.find(p => p.id === id)?.memo, 'private memo');
    assert.deepEqual(store.projects.map(p => p.id), [id, child.id]);
    const edited = await call('project_update', { id, name: '门户', favorite: true });
    assert.equal(edited.groupId, group.id);
    assert.equal(saved().projects[0].memo, 'private memo');
    const listed = await call('project_list', { query: '门户', groupId: group.id });
    assert.ok(Array.isArray(listed.projects));
    assert.deepEqual(listed.projects.map(p => p.id), [id]);
    // 可选筛选字段传空串时视为未筛选，不报错。
    const unfiltered = await call('project_list', { query: '', groupId: '   ' });
    assert.equal((unfiltered.projects as unknown[]).length, 2);
    const result = await call('project_command', { id, action: 'add', name: '检查', command: 'npm run check' });
    const commandId = result.commandId;
    assert.ok(commandId);
    // visibleScripts 与 list / setQuick 口径保持一致。
    const webProject = store.projects.find(p => p.id === id)!;
    webProject.scripts = ['dev', 'build:internal-only'];
    webProject.visibleScripts = ['dev'];
    assert.deepEqual((await call('project_command', { id, action: 'list' })).scripts, ['dev']);
    const search = async (query: string, groupId?: string) => {
      const response = await call('project_list', { query, groupId });
      assert.equal(response.ok, true);
      return (response.projects as { id: string }[]).map(p => p.id);
    };
    assert.deepEqual(await search('工作 MH ui DEV 检查'), [id]);
    assert.deepEqual(await search('门户', 'missing'), []);
    assert.deepEqual(await search('门户 build-internal-only'), []);
    assert.deepEqual(await search('private memo'), []);
    assert.deepEqual(await search('npm run check'), []);
    await call('project_group', { action: 'rename', id: group.id, name: '沙盒示例' });
    assert.deepEqual(await search('工作'), []);
    assert.deepEqual(await search('SH menhu', String(group.id)), [id]);
    assert.deepEqual(await search('沙盒 - 门户'), [id]);
    assert.deepEqual(await search('启动服务'), [child.id]);
    assert.deepEqual(await search('qdfw'), [child.id]);
    assert.deepEqual(await search('java_run'), []);
    await call('project_update', { id, description: '绿色：能源门户' });
    assert.deepEqual(await search('lvse'), [id]);
    assert.deepEqual(await search('绿色能源'), [id]);
    const updatedWebProject = store.projects.find(p => p.id === id)!;
    updatedWebProject.frontendEnvGroups = [{
      id: 'env-1', name: 'prod', filePath: '.env.prod',
      entries: [{ key: 'MCP_SECRET_ENV_KEY', value: 'hidden' }],
    }];
    assert.deepEqual(await search('MCP_SECRET_ENV_KEY'), []);
    updatedWebProject.frontendEnvGroups = undefined;
    updatedWebProject.visibleScripts = undefined;
    assert.deepEqual(await search('门户 build-internal-only'), [id]);
    updatedWebProject.scripts = ['dev'];
    const custom = { type: 'custom', id: commandId };
    const dev = { type: 'script', id: 'dev' };
    assert.equal((await call('project_command', { id, action: 'setQuick', quickCommands: [custom, custom] })).ok, false);
    assert.deepEqual((await call('project_command', { id, action: 'setQuick', quickCommands: [custom, dev] })).quickCommands, [custom, dev]);
    // 正在运行的自定义命令不允许直接修改或删除。
    const runningCmdKey = getProjectCommandRunId(String(id), 'custom', String(commandId));
    store.runningStatus[runningCmdKey] = true;
    assert.match(String((await call('project_command', { id, action: 'update', commandId, command: 'npm run lint' })).error), /运行/);
    assert.match(String((await call('project_command', { id, action: 'remove', commandId })).error), /运行/);
    delete store.runningStatus[runningCmdKey];
    await call('project_command', { id, action: 'update', commandId, command: 'npm run lint' });
    assert.equal(saved().projects[0].customCommands.find((c: CustomCommand) => c.id === commandId).command, 'npm run lint');
    const detail = await call('project_get', { id });
    assert.deepEqual(detail.childIds, [child.id]);
    assert.doesNotMatch(JSON.stringify(detail), /private memo|npm run lint/);
    assert.equal((await call('project_command', { id, action: 'run', commandId })).ok, false);
    assert.ok(Array.isArray(detail.customCommands));
    assert.equal((await call('project_command', { id, action: 'remove', commandId: detail.customCommands[0].id })).ok, false);
    assert.deepEqual((await call('project_command', { id, action: 'remove', commandId })).quickCommands, [dev]);
    const batch = await call('project_batch', { operations: [
      { tool: 'project_group', arguments: { action: 'remove', id: group.id } },
      { tool: 'project_update', arguments: { id, description: '保留' } },
      { tool: 'project_batch', arguments: {} },
      { tool: 'project_remove', arguments: { id, cascade: true } },
    ] });
    assert.equal(batch.failedIndex, 2);
    assert.equal(saved().projects[0].groupId, undefined);
    assert.equal(saved().projects[0].description, '保留');
    assert.equal((await call('project_batch', { operations: Array(51).fill({}) })).ok, false);
    assert.equal((await call('project_remove', { id })).ok, false);
    assert.equal(typeof child.id, 'string');
    store.runningProjectCount[child.id] = 1;
    assert.match(String((await call('project_remove', { id, cascade: true })).error), /运行/);
    delete store.runningProjectCount[child.id];
    const editor = useWorkspaceEditorStore();
    await editor.openText(store.projects[1], 'pom.xml');
    editor.updateContent(child.id, 'pom.xml', 'unsaved');
    assert.match(String((await call('project_remove', { id, cascade: true })).error), /未保存/);
    editor.updateContent(child.id, 'pom.xml', '<project/>');
    assert.deepEqual((await call('project_remove', { id, cascade: true })).removedIds, [id, child.id]);
    assert.deepEqual(saved().projects, []);
    assert.ok(existsSync(join(java, 'pom.xml')));
    writeFileSync(config, '{invalid');
    assert.equal((await loadData()).state, 'read-only');
    assert.equal((await call('project_add', { path: web })).ok, false);
    assert.equal(readFileSync(config, 'utf8'), '{invalid');
    console.log(`${platform} project tools tests passed`);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}
