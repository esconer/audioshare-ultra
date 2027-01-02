import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { StudioDspEngine } from "./dspEngine";

class FakeAudioParam {
  value = 0;
  cancelScheduledValues() {}
  setTargetAtTime(v: number) {
    this.value = v;
  }
  setValueAtTime(v: number) {
    this.value = v;
  }
  exponentialRampToValueAtTime(v: number) {
    this.value = v;
  }
}

class FakeNode {
  connect() {
    return this;
  }
  disconnect() {}
}

class FakeFilter extends FakeNode {
  type = "";
  frequency = new FakeAudioParam();
  Q = new FakeAudioParam();
  gain = new FakeAudioParam();
}

class FakeGain extends FakeNode {
  gain = new FakeAudioParam();
}

class FakePanner extends FakeNode {
  pan = new FakeAudioParam();
}

class FakeAnalyser extends FakeNode {
  fftSize = 0;
  smoothingTimeConstant = 0;
  getFloatTimeDomainData(buf: Float32Array) {
    buf.fill(0.1);
  }
  getByteFrequencyData(buf: Uint8Array) {
    buf.fill(42);
  }
}

class FakeOsc extends FakeNode {
  type = "";
  frequency = new FakeAudioParam();
  start() {}
  stop() {}
}

class FakeBufferSource extends FakeNode {
  buffer: unknown = null;
  start() {}
}

class FakeAudioContext {
  state: AudioContextState = "suspended";
  currentTime = 0;
  sampleRate = 48000;
  destination = new FakeNode();
  onstatechange: (() => void) | null = null;
  resumeImpl: () => Promise<void> = async () => {
    this.state = "running";
    this.onstatechange?.();
  };

  async resume(): Promise<void> {
    return this.resumeImpl();
  }
  createBiquadFilter() {
    return new FakeFilter();
  }
  createGain() {
    return new FakeGain();
  }
  createStereoPanner() {
    return new FakePanner();
  }
  createChannelSplitter() {
    return new FakeNode();
  }
  createAnalyser() {
    return new FakeAnalyser();
  }
  createOscillator() {
    return new FakeOsc();
  }
  createBuffer(_ch: number, len: number) {
    return { getChannelData: () => new Float32Array(len) };
  }
  createBufferSource() {
    return new FakeBufferSource();
  }
}

let lastCtx: FakeAudioContext | null = null;
const origWindow = (globalThis as { window?: unknown }).window;

beforeEach(() => {
  lastCtx = null;
  class TrackedAudioContext extends FakeAudioContext {
    constructor() {
      super();
      lastCtx = this;
    }
  }
  (globalThis as { window?: unknown }).window = {
    AudioContext: TrackedAudioContext,
    setInterval: (_fn: () => void, _ms: number) => 1,
    clearInterval: (_id: number) => {},
  };
});

afterEach(() => {
  if (origWindow === undefined) {
    delete (globalThis as { window?: unknown }).window;
  } else {
    (globalThis as { window?: unknown }).window = origWindow;
  }
});

describe("StudioDspEngine", () => {
  test("start() awaits resume() and succeeds when running", async () => {
    const engine = new StudioDspEngine();
    const ok = await engine.start(0, 0, 0, 0, 0);
    expect(ok).toBe(true);
    expect(engine.isRunning()).toBe(true);
    expect(engine.getLiveLevels()).not.toBeNull();
    engine.stop();
  });

  test("start() returns false when resume() rejects or stays suspended", async () => {
    const engine = new StudioDspEngine();
    const first = engine.start(0, 0, 0, 0, 0);
    lastCtx!.resumeImpl = async () => {
      throw new Error("autoplay blocked");
    };
    expect(await first).toBe(true);
    engine.stop();

    lastCtx!.state = "suspended";
    const ok = await engine.start(0, 0, 0, 0, 0);
    expect(ok).toBe(false);
    expect(engine.isRunning()).toBe(false);
    expect(engine.getLiveLevels()).toBeNull();
  });

  test("superseded start() returns false and does not hijack active session", async () => {
    const engine = new StudioDspEngine();
    const firstPromise = engine.start(0, 0, 0, 0, 0);
    expect(await firstPromise).toBe(true);
    engine.stop();

    const ctx = lastCtx!;
    ctx.state = "suspended";
    const resolvers: Array<() => void> = [];
    ctx.resumeImpl = () =>
      new Promise<void>((res) => {
        resolvers.push(() => {
          ctx.state = "running";
          res();
        });
      });

    const pending1 = engine.start(0, 0, 0, 0, 0);
    const pending2 = engine.start(2, 0, 0, 0, 0);
    expect(resolvers.length).toBe(2);
    resolvers[1]();
    expect(await pending2).toBe(true);
    resolvers[0]();
    expect(await pending1).toBe(false);
    expect(engine.isRunning()).toBe(true);
    engine.stop();
  });

  test("onstatechange stops running engine and notifies callback when suspended", async () => {
    const engine = new StudioDspEngine();
    const transitions: boolean[] = [];
    engine.setOnRunningChange((r) => transitions.push(r));
    expect(await engine.start(0, 0, 0, 0, 0)).toBe(true);

    lastCtx!.state = "suspended";
    lastCtx!.onstatechange?.();

    expect(engine.isRunning()).toBe(false);
    expect(engine.getLiveLevels()).toBeNull();
    expect(transitions).toEqual([false]);
  });

  test("stop() cancels an in-flight start() awaiting resume()", async () => {
    const engine = new StudioDspEngine();
    expect(await engine.start(0, 0, 0, 0, 0)).toBe(true);
    engine.stop();

    const ctx = lastCtx!;
    ctx.state = "suspended";
    let resolveResume!: () => void;
    ctx.resumeImpl = () =>
      new Promise<void>((res) => {
        resolveResume = () => {
          ctx.state = "running";
          res();
        };
      });

    const pending = engine.start(0, 0, 0, 0, 0);
    engine.stop();
    resolveResume();
    expect(await pending).toBe(false);
    expect(engine.isRunning()).toBe(false);
    expect(engine.getLiveLevels()).toBeNull();
  });
});
