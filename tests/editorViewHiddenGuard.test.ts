import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { EditorView } from '@codemirror/view';
import { installEditorViewPosAtCoordsGuard } from '../src/utils/editorViewGuard';

/***********************编辑器必须安装保护*********************/

const lightweightEditor = readFileSync(resolve(process.cwd(), 'src/components/dashboard/LightweightEditor.vue'), 'utf8');
assert.match(
  lightweightEditor,
  /import \{ installEditorViewPosAtCoordsGuard \} from '\.\.\/\.\.\/utils\/editorViewGuard';/,
  'LightweightEditor 必须引入坐标换算保护',
);
assert.match(
  lightweightEditor,
  /installEditorViewPosAtCoordsGuard\(\);/,
  'LightweightEditor 必须实际安装坐标换算保护，否则隐藏页签的 hover 回调仍会崩溃',
);

/***********************隐藏状态下的坐标换算保护*********************/

const originalPosAtCoords = EditorView.prototype.posAtCoords;
const originalPosAndSideAtCoords = EditorView.prototype.posAndSideAtCoords;

installEditorViewPosAtCoordsGuard();
installEditorViewPosAtCoordsGuard();

assert.notEqual(EditorView.prototype.posAtCoords, originalPosAtCoords, '必须包装 posAtCoords');
assert.notEqual(EditorView.prototype.posAndSideAtCoords, originalPosAndSideAtCoords, '必须包装 posAndSideAtCoords');

function fakeView(connected: boolean, width: number, height: number): EditorView {
  const rect = { x: 0, y: 0, top: 0, left: 0, right: width, bottom: height, width, height, toJSON: () => rect };
  return {
    dom: {
      isConnected: connected,
      getBoundingClientRect: () => rect,
    },
  } as unknown as EditorView;
}

const coords = { x: 12, y: 34 };

assert.equal(
  EditorView.prototype.posAtCoords.call(fakeView(false, 800, 600), coords),
  null,
  'KeepAlive 把编辑器移出文档后，坐标换算必须直接返回 null（原实现会以 undefined.isText 崩溃）',
);
assert.equal(
  EditorView.prototype.posAtCoords.call(fakeView(true, 800, 0), coords),
  null,
  '高度塌陷时同样没有可测量矩形，必须返回 null',
);
assert.equal(
  EditorView.prototype.posAndSideAtCoords.call(fakeView(true, 0, 0), coords),
  null,
  'posAndSideAtCoords 走同一套扫描逻辑，也需要拦截',
);

assert.throws(
  () => EditorView.prototype.posAtCoords.call(fakeView(true, 800, 600), coords),
  TypeError,
  '编辑器正常可见时必须继续调用原始实现，不能被提前拦截',
);

console.log('editor view hidden guard tests passed');
