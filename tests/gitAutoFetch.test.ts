import assert from 'node:assert/strict';
import {
  createGitAutoFetchScheduler,
  DEFAULT_AUTO_FETCH_INTERVAL_MS,
  pickStalestAutoFetchTarget,
  type GitAutoFetchTarget,
  type GitAutoFetchTimerApi,
} from '../src/utils/gitAutoFetch';

/***********************可注入的假计时器*********************/

function createFakeTimers() {
  let seq = 0;
  const handlers = new Map<number, { fn: () => void; ms: number }>();
  const api: GitAutoFetchTimerApi = {
    setInterval: (fn, ms) => {
      seq += 1;
      handlers.set(seq, { fn, ms });
      return seq as unknown as ReturnType<typeof setInterval>;
    },
    clearInterval: handle => {
      handlers.delete(handle as unknown as number);
    },
  };
  return {
    api,
    fire: () => {
      for (const { fn } of [...handlers.values()]) fn();
    },
    activeCount: () => handlers.size,
    intervals: () => [...handlers.values()].map(handler => handler.ms),
  };
}

const target: GitAutoFetchTarget = { projectId: 'p1', path: 'F:/repo' };
const flush = () => new Promise(resolve => setTimeout(resolve, 0));

async function main(): Promise<void> {
  /***********************定时触发与默认间隔*********************/
  {
    const timers = createFakeTimers();
    const ticks: GitAutoFetchTarget[] = [];
    const scheduler = createGitAutoFetchScheduler({
      timers: timers.api,
      resolveTarget: () => target,
      onTick: next => { ticks.push(next); },
    });

    assert.equal(scheduler.intervalMs, DEFAULT_AUTO_FETCH_INTERVAL_MS);
    assert.ok(scheduler.intervalMs >= 60_000, '默认间隔不能太频繁');

    scheduler.start();
    scheduler.start();
    assert.equal(timers.activeCount(), 1, '重复 start 不应叠加定时器');
    assert.deepEqual(timers.intervals(), [DEFAULT_AUTO_FETCH_INTERVAL_MS]);

    timers.fire();
    await flush();
    assert.deepEqual(ticks, [target]);

    scheduler.stop();
    assert.equal(timers.activeCount(), 0);
    timers.fire();
    await flush();
    assert.equal(ticks.length, 1, 'stop 之后不应再触发');
  }

  /***********************不可见 / 无目标时跳过*********************/
  {
    const timers = createFakeTimers();
    let visible = false;
    const ticks: GitAutoFetchTarget[] = [];
    const scheduler = createGitAutoFetchScheduler({
      timers: timers.api,
      isVisible: () => visible,
      resolveTarget: () => target,
      onTick: next => { ticks.push(next); },
    });
    scheduler.start();

    timers.fire();
    await flush();
    assert.equal(ticks.length, 0, '窗口不可见时不检查');

    visible = true;
    timers.fire();
    await flush();
    assert.equal(ticks.length, 1);

    scheduler.stop();

    let called = 0;
    const emptyScheduler = createGitAutoFetchScheduler({
      timers: timers.api,
      resolveTarget: () => null,
      onTick: () => { called += 1; },
    });
    emptyScheduler.nudge();
    await flush();
    assert.equal(called, 0, '没有可检查的仓库时什么也不做');
  }

  /***********************上一轮未结束不叠加*********************/
  {
    const timers = createFakeTimers();
    let release: (() => void) | null = null;
    let calls = 0;
    const scheduler = createGitAutoFetchScheduler({
      timers: timers.api,
      resolveTarget: () => target,
      onTick: () => new Promise<void>(resolve => {
        calls += 1;
        release = resolve;
      }),
    });
    scheduler.start();

    scheduler.nudge();
    scheduler.nudge();
    timers.fire();
    await flush();
    assert.equal(calls, 1, '请求还没回来时不应重复发起');
    assert.equal(scheduler.isRunning(), true);

    release!();
    await flush();
    assert.equal(scheduler.isRunning(), false, '结束后恢复可检查状态');

    scheduler.nudge();
    await flush();
    assert.equal(calls, 2);
    release!();
    await flush();
    scheduler.stop();
  }

  /***********************异常不打断调度*********************/
  {
    const timers = createFakeTimers();
    let calls = 0;
    const scheduler = createGitAutoFetchScheduler({
      timers: timers.api,
      resolveTarget: () => target,
      onTick: () => {
        calls += 1;
        throw new Error('network down');
      },
    });
    scheduler.nudge();
    await flush();
    assert.equal(calls, 1);
    assert.equal(scheduler.isRunning(), false, '抛错也要释放占用，否则以后再也不检查');

    scheduler.nudge();
    await flush();
    assert.equal(calls, 2);
    scheduler.stop();
  }

  /***********************列表页轮转挑选最久未检查的仓库*********************/
  {
    assert.equal(pickStalestAutoFetchTarget([], () => 0), null, '没有候选时返回 null');

    const a: GitAutoFetchTarget = { projectId: 'a', path: 'F:/a' };
    const b: GitAutoFetchTarget = { projectId: 'b', path: 'F:/b' };
    const c: GitAutoFetchTarget = { projectId: 'c', path: 'F:/c' };
    const times: Record<string, number> = { a: 0, b: 500, c: 100 };

    assert.equal(pickStalestAutoFetchTarget([a, b, c], id => times[id])?.projectId, 'a', '从未检查过的优先');
    times.a = 900;
    assert.equal(pickStalestAutoFetchTarget([a, b, c], id => times[id])?.projectId, 'c', '其次选时间戳最早的');
    times.c = 1200;
    assert.equal(pickStalestAutoFetchTarget([a, b, c], id => times[id])?.projectId, 'b');
    times.b = 1300;
    assert.equal(pickStalestAutoFetchTarget([a, b, c], id => times[id])?.projectId, 'a', '轮转一圈后回到最久没查的');

    assert.equal(
      pickStalestAutoFetchTarget([a, c], () => 700)?.projectId,
      'a',
      '时间戳相同时按传入顺序取第一个，保证轮转稳定',
    );
  }

  /***********************间隔下限保护*********************/
  {
    const timers = createFakeTimers();
    const scheduler = createGitAutoFetchScheduler({
      timers: timers.api,
      intervalMs: 1000,
      resolveTarget: () => target,
      onTick: () => {},
    });
    scheduler.start();
    assert.equal(scheduler.intervalMs, 30_000, '过小的间隔会被抬到下限，避免频繁打网络');
    assert.deepEqual(timers.intervals(), [30_000]);
    scheduler.stop();
  }
}

main()
  .then(() => console.log('gitAutoFetch tests passed'))
  .catch(error => {
    console.error(error);
    process.exit(1);
  });
