import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { createRequire } from 'node:module';
import vm from 'node:vm';

const read = (file: string) => fs.readFileSync(path.resolve(process.cwd(), file), 'utf8');
const ztoolsPreload = read('ztools/preload.js');
const utoolsPreload = read('utools/preload.js');

assert.equal(utoolsPreload, ztoolsPreload, 'uTools 与 ZTools 插件 preload 必须保持一致');
assert(!ztoolsPreload.includes('spawn(editor, [path], { shell: false })'), '不能直接 spawn 未经解析的编辑器命令');
assert(ztoolsPreload.includes('function resolveWindowsEditorCommand'), '应解析常见编辑器命令到实际可执行文件');
assert(ztoolsPreload.includes('function spawnWindowsCommandFile'), 'Windows .cmd/.bat 编辑器应通过 cmd.exe 安全启动');
assert(ztoolsPreload.includes("if (typeof platform.shellOpenPath === 'function')"), '打开文件夹应优先使用宿主 shellOpenPath');

const temporaryRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'pm-plugin-external-open-'));
const openedFolders: string[] = [];

(globalThis as any).window = {};
(globalThis as any).ztools = {
  getPath: () => temporaryRoot,
  shellOpenPath: async (target: string) => {
    openedFolders.push(target);
    return { success: true };
  },
  shellShowItemInFolder: () => undefined,
  shellOpenExternal: () => undefined,
};

const requireFromHere = createRequire(import.meta.url);
const preloadResolved = requireFromHere.resolve(path.resolve(process.cwd(), 'ztools/preload.js'));
delete requireFromHere.cache[preloadResolved];
requireFromHere(preloadResolved);
const services = (globalThis as any).window.services as {
  openFolder(folderPath: string): Promise<void>;
  openInEditor(targetPath: string, editor?: string): Promise<void>;
};
assert(services && typeof services.openFolder === 'function' && typeof services.openInEditor === 'function');

async function waitForFile(filePath: string, timeoutMs = 5000): Promise<string> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (fs.existsSync(filePath)) return fs.readFileSync(filePath, 'utf8');
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  throw new Error(`Timed out waiting for ${filePath}`);
}

async function main() {
  const projectDir = path.join(temporaryRoot, 'project folder');
  fs.mkdirSync(projectDir, { recursive: true });

  /***********************文件夹打开*********************/
  await services.openFolder(projectDir);
  assert.deepEqual(openedFolders, [path.resolve(projectDir)], '打开文件夹应调用宿主 shellOpenPath 并传入绝对路径');
  await assert.rejects(
    () => services.openFolder(path.join(temporaryRoot, 'missing-folder')),
    /does not exist/,
    '目录不存在时应返回明确错误',
  );

  /***********************编辑器错误处理*********************/
  await assert.rejects(
    () => services.openInEditor(projectDir, 'definitely-missing-editor-xyz'),
    /未找到编辑器命令/,
    '缺失编辑器应给出明确错误而不是抛出未处理的 spawn ENOENT',
  );
  await assert.rejects(
    () => services.openInEditor(projectDir, 'bad;calc'),
    /Disallowed editor/,
    '应继续拒绝非法编辑器配置',
  );

  /***********************Windows 实际启动编辑器*********************/
  if (process.platform === 'win32') {
    const marker = path.join(temporaryRoot, 'editor-marker.txt');
    const previousEnv = {
      PATH: process.env.PATH,
      LOCALAPPDATA: process.env.LOCALAPPDATA,
      FAKE_EDITOR_MARKER: process.env.FAKE_EDITOR_MARKER,
    };
    const fakeCmd = (outputExpression: string) => [
      '@echo off',
      `> "%FAKE_EDITOR_MARKER%" echo ${outputExpression}`,
      '',
    ].join('\r\n');

    try {
      process.env.FAKE_EDITOR_MARKER = marker;

      // 1) 自定义编辑器绝对路径，路径中包含空格，通过 .cmd 启动
      const editorDir = path.join(temporaryRoot, 'tools with space');
      fs.mkdirSync(editorDir, { recursive: true });
      const absoluteCmd = path.join(editorDir, 'Fake Editor.cmd');
      fs.writeFileSync(absoluteCmd, fakeCmd('%~1'), 'utf8');

      fs.rmSync(marker, { force: true });
      await services.openInEditor(projectDir, absoluteCmd);
      const absoluteOutput = await waitForFile(marker);
      assert(
        absoluteOutput.includes(projectDir),
        `绝对路径 .cmd 编辑器应收到完整项目路径，实际输出: ${JSON.stringify(absoluteOutput)}`,
      );

      // 2) 简单命令名通过 PATH + PATHEXT 解析（模拟自定义命令配置）
      const binDir = path.join(temporaryRoot, 'path bin');
      fs.mkdirSync(binDir, { recursive: true });
      const pathCmd = path.join(binDir, 'fake-editor.cmd');
      fs.writeFileSync(pathCmd, fakeCmd('%~1'), 'utf8');

      fs.rmSync(marker, { force: true });
      process.env.PATH = `${binDir}${path.delimiter}${previousEnv.PATH || ''}`;
      await services.openInEditor(projectDir, 'fake-editor');
      const pathOutput = await waitForFile(marker);
      assert(
        pathOutput.includes(projectDir),
        `PATH 中 .cmd 编辑器应收到完整项目路径，实际输出: ${JSON.stringify(pathOutput)}`,
      );

      // 3) 默认配置 "code" 应自动解析到 VS Code 安装目录中的可执行入口
      const fakeLocalAppData = path.join(temporaryRoot, 'local app data');
      const fakeVsCodeBin = path.join(fakeLocalAppData, 'Programs', 'Microsoft VS Code', 'bin');
      fs.mkdirSync(fakeVsCodeBin, { recursive: true });
      fs.writeFileSync(path.join(fakeVsCodeBin, 'code.cmd'), fakeCmd('%~1'), 'utf8');

      fs.rmSync(marker, { force: true });
      process.env.LOCALAPPDATA = fakeLocalAppData;
      process.env.PATH = binDir;
      await services.openInEditor(projectDir, 'code');
      const codeOutput = await waitForFile(marker);
      assert(
        codeOutput.includes(projectDir),
        `默认 code 配置应解析到 VS Code 安装入口，实际输出: ${JSON.stringify(codeOutput)}`,
      );

      // 4) 自定义编辑器绝对 .exe 路径应直接 spawn（不经过 shell）
      const jsEditor = path.join(temporaryRoot, 'fake-node-editor.js');
      fs.writeFileSync(
        jsEditor,
        "require('fs').writeFileSync(process.env.FAKE_EDITOR_MARKER, process.argv[1], 'utf8');\n",
        'utf8',
      );
      fs.rmSync(marker, { force: true });
      await services.openInEditor(jsEditor, process.execPath);
      const exeOutput = await waitForFile(marker);
      assert(
        exeOutput.includes(jsEditor),
        `绝对路径 .exe 编辑器应直接启动并接收目标参数，实际输出: ${JSON.stringify(exeOutput)}`,
      );
    } finally {
      if (previousEnv.PATH === undefined) delete process.env.PATH;
      else process.env.PATH = previousEnv.PATH;
      if (previousEnv.LOCALAPPDATA === undefined) delete process.env.LOCALAPPDATA;
      else process.env.LOCALAPPDATA = previousEnv.LOCALAPPDATA;
      if (previousEnv.FAKE_EDITOR_MARKER === undefined) delete process.env.FAKE_EDITOR_MARKER;
      else process.env.FAKE_EDITOR_MARKER = previousEnv.FAKE_EDITOR_MARKER;
    }
  }

  // 宿主 shellOpenPath 返回对象失败、非空错误串或 false 时，均应回退到系统命令，
  // 且回退命令本身失败时保留宿主错误提示（使用 mock spawn，不拉起真实外部程序）。
  const spawnedCalls: Array<{ command: string; args: string[] }> = [];
  let mockSpawnShouldFail = false;
  let hostOpenResult: unknown = { success: false, error: 'host shell open failed' };
  const sandboxContext = vm.createContext({
    process, Buffer, URL, console, setTimeout, clearTimeout, setInterval, clearInterval,
    window: {},
    ztools: {
      getPath: () => temporaryRoot,
      shellOpenPath: async () => hostOpenResult,
      shellShowItemInFolder: () => undefined,
      shellOpenExternal: () => undefined,
    },
    require(id: string) {
      if (id !== 'child_process') return requireFromHere(id);
      return {
        ...requireFromHere(id),
        spawn(command: string, args: string[]) {
          spawnedCalls.push({ command, args });
          const fakeChild = new EventEmitter() as EventEmitter & { unref: () => void };
          fakeChild.unref = () => undefined;
          queueMicrotask(() => {
            if (mockSpawnShouldFail) fakeChild.emit('error', new Error('fallback spawn failed'));
            else fakeChild.emit('spawn');
          });
          return fakeChild;
        },
      };
    },
  });
  vm.runInContext(ztoolsPreload, sandboxContext);
  const sandboxServices = sandboxContext.window.services as {
    openFolder(folderPath: string): Promise<void>;
    revealInFolder(filePath: string): Promise<void>;
  };

  for (const failureResult of [
    { success: false, error: 'host object failure' },
    'Electron shell.openPath error string',
    false,
  ]) {
    spawnedCalls.length = 0;
    mockSpawnShouldFail = false;
    hostOpenResult = failureResult;
    await sandboxServices.openFolder(projectDir);
    assert.equal(spawnedCalls.length, 1, `宿主返回 ${JSON.stringify(failureResult)} 时应触发系统命令回退`);
    assert.deepEqual(Array.from(spawnedCalls[0].args), [path.resolve(projectDir)]);
  }

  mockSpawnShouldFail = true;
  hostOpenResult = 'Electron shell.openPath error string';
  await assert.rejects(
    () => sandboxServices.openFolder(projectDir),
    /Electron shell\.openPath error string/,
    '宿主与回退均失败时应上报宿主错误',
  );

  if (process.platform === 'win32') {
    spawnedCalls.length = 0;
    mockSpawnShouldFail = false;
    await sandboxServices.revealInFolder(projectDir);
    assert.equal(spawnedCalls.length, 1, 'revealInFolder 在 Windows 应通过 checked spawn 启动解析后的 Explorer');
    assert.match(spawnedCalls[0].command, /explorer\.exe$/i);
    assert.deepEqual(Array.from(spawnedCalls[0].args), ['/select,', projectDir]);
  }

  console.log('plugin external open tests passed');
}

main()
  .catch(error => {
    console.error(error);
    process.exitCode = 1;
  })
  .finally(() => {
    fs.rmSync(temporaryRoot, { recursive: true, force: true });
  });
