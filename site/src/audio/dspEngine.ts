// Pure Web Audio API Live DSP Engine for AudioShare Ultra Marketing Site
// Synthesizes a subtle, warm studio test groove routed through real 3-band BiquadFilter EQ,
// 2D Room Stage StereoPanner + distance attenuation, and dual-channel AnalyserNodes.

export interface LiveAudioLevels {
  leftNorm: number;  // 0..1
  rightNorm: number; // 0..1
  dbfs: number;      // -48..0
  fft: Uint8Array;   // 64 bins
}

export class StudioDspEngine {
  private ctx: AudioContext | null = null;
  private masterGain: GainNode | null = null;
  private lowFilter: BiquadFilterNode | null = null;
  private midFilter: BiquadFilterNode | null = null;
  private highFilter: BiquadFilterNode | null = null;
  private panner: StereoPannerNode | null = null;
  private stageGain: GainNode | null = null;
  private analyserL: AnalyserNode | null = null;
  private analyserR: AnalyserNode | null = null;
  private analyserFFT: AnalyserNode | null = null;
  private timeBufL = new Float32Array(256);
  private timeBufR = new Float32Array(256);
  private fftBuf = new Uint8Array(64);
  private seqTimer: number | null = null;
  private step = 0;
  private running = false;
  private startGen = 0;
  private onRunningChange: ((running: boolean) => void) | null = null;

  public setOnRunningChange(cb: ((running: boolean) => void) | null): void {
    this.onRunningChange = cb;
  }

  private ensureContext(): AudioContext | null {
    if (typeof window === "undefined") return null;
    const AudioCtx = window.AudioContext || (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!AudioCtx) return null;

    if (!this.ctx) {
      this.ctx = new AudioCtx();
      this.ctx.onstatechange = () => {
        if (this.ctx && this.ctx.state !== "running" && this.running) {
          this.running = false;
          if (this.seqTimer !== null) {
            window.clearInterval(this.seqTimer);
            this.seqTimer = null;
          }
          this.onRunningChange?.(false);
        }
      };
      this.lowFilter = this.ctx.createBiquadFilter();
      this.lowFilter.type = "lowshelf";
      this.lowFilter.frequency.value = 90;

      this.midFilter = this.ctx.createBiquadFilter();
      this.midFilter.type = "peaking";
      this.midFilter.frequency.value = 2500;
      this.midFilter.Q.value = 1.1;

      this.highFilter = this.ctx.createBiquadFilter();
      this.highFilter.type = "highshelf";
      this.highFilter.frequency.value = 10000;

      this.panner = this.ctx.createStereoPanner();
      this.stageGain = this.ctx.createGain();
      this.stageGain.gain.value = 0.85;

      this.masterGain = this.ctx.createGain();
      this.masterGain.gain.value = 0.0001;

      const splitter = this.ctx.createChannelSplitter(2);
      this.analyserL = this.ctx.createAnalyser();
      this.analyserR = this.ctx.createAnalyser();
      this.analyserFFT = this.ctx.createAnalyser();
      this.analyserL.fftSize = 256;
      this.analyserR.fftSize = 256;
      this.analyserFFT.fftSize = 128;
      this.analyserFFT.smoothingTimeConstant = 0.72;

      this.lowFilter.connect(this.midFilter);
      this.midFilter.connect(this.highFilter);
      this.highFilter.connect(this.panner);
      this.panner.connect(this.stageGain);
      this.stageGain.connect(this.masterGain);
      this.masterGain.connect(this.ctx.destination);

      this.masterGain.connect(splitter);
      splitter.connect(this.analyserL, 0);
      splitter.connect(this.analyserR, 1);
      this.masterGain.connect(this.analyserFFT);
    }

    return this.ctx;
  }

  public isRunning(): boolean {
    return this.running;
  }

  public async start(
    bass: number,
    mid: number,
    air: number,
    panX: number,
    distNorm: number,
    crossfeed = false
  ): Promise<boolean> {
    const gen = ++this.startGen;
    const ctx = this.ensureContext();
    if (!ctx || !this.masterGain) return false;

    if (ctx.state === "suspended") {
      try {
        await ctx.resume();
      } catch {
        return false;
      }
    }
    if (gen !== this.startGen || ctx.state !== "running") return false;

    this.setEQ(bass, mid, air);
    this.setStage(panX, distNorm, crossfeed);

    if (this.running) return true;
    this.running = true;

    const now = ctx.currentTime;
    this.masterGain.gain.cancelScheduledValues(now);
    this.masterGain.gain.setTargetAtTime(0.32, now, 0.06);

    // 118 BPM subtle warm studio groove (sub kick, Rhodes triad pulse, crisp top hat)
    const bassNotes = [55, 55, 65.41, 73.42, 55, 55, 82.41, 73.42]; // A1, C2, D2, E2
    const chordRoots = [220, 261.63, 293.66, 329.63];

    const playStep = () => {
      if (!this.running || !this.ctx || !this.lowFilter) return;
      const t = this.ctx.currentTime;
      const s = this.step % 16;
      this.step++;

      // Warm sub-bass pulse on beats 0, 4, 8, 12 (and syncopated 14)
      if (s % 4 === 0 || s === 14) {
        const osc = this.ctx.createOscillator();
        const g = this.ctx.createGain();
        osc.type = "triangle";
        const freq = bassNotes[Math.floor(s / 2) % bassNotes.length];
        osc.frequency.setValueAtTime(freq * 1.4, t);
        osc.frequency.exponentialRampToValueAtTime(freq, t + 0.06);
        g.gain.setValueAtTime(0.55, t);
        g.gain.exponentialRampToValueAtTime(0.001, t + 0.24);
        osc.connect(g);
        g.connect(this.lowFilter);
        osc.start(t);
        osc.stop(t + 0.26);
      }

      // Soft studio chord stab on 0 and 8
      if (s === 0 || s === 8) {
        const base = chordRoots[(Math.floor(this.step / 16)) % chordRoots.length];
        [1, 1.2, 1.5, 1.8].forEach((mult, idx) => {
          if (!this.ctx || !this.lowFilter) return;
          const osc = this.ctx.createOscillator();
          const g = this.ctx.createGain();
          osc.type = idx % 2 === 0 ? "sine" : "triangle";
          osc.frequency.setValueAtTime(base * mult, t);
          g.gain.setValueAtTime(0.09, t);
          g.gain.exponentialRampToValueAtTime(0.0008, t + 0.65);
          osc.connect(g);
          g.connect(this.lowFilter);
          osc.start(t);
          osc.stop(t + 0.68);
        });
      }

      // Crisp studio air/hat tick on off-beats (showcases 10 kHz Air band!)
      if (s % 2 === 1) {
        const bufSize = Math.floor(this.ctx.sampleRate * 0.035);
        const buf = this.ctx.createBuffer(1, bufSize, this.ctx.sampleRate);
        const ch = buf.getChannelData(0);
        for (let i = 0; i < bufSize; i++) {
          ch[i] = (Math.random() * 2 - 1) * Math.exp(-i / (bufSize * 0.22));
        }
        const noise = this.ctx.createBufferSource();
        noise.buffer = buf;
        const hp = this.ctx.createBiquadFilter();
        hp.type = "highpass";
        hp.frequency.value = 6500;
        const g = this.ctx.createGain();
        g.gain.setValueAtTime(s % 4 === 3 ? 0.22 : 0.12, t);
        g.gain.exponentialRampToValueAtTime(0.001, t + 0.035);
        noise.connect(hp);
        hp.connect(g);
        g.connect(this.lowFilter);
        noise.start(t);
      }
    };

    playStep();
    this.seqTimer = window.setInterval(playStep, 127); // 16th notes @ ~118 BPM
    return true;
  }

  public stop(): void {
    this.startGen++;
    this.running = false;
    if (this.seqTimer !== null) {
      window.clearInterval(this.seqTimer);
      this.seqTimer = null;
    }
    if (this.ctx && this.masterGain) {
      const now = this.ctx.currentTime;
      this.masterGain.gain.cancelScheduledValues(now);
      this.masterGain.gain.setTargetAtTime(0.0001, now, 0.04);
    }
  }

  public setEQ(bass: number, mid: number, air: number): void {
    if (!this.ctx || !this.lowFilter || !this.midFilter || !this.highFilter) return;
    const now = this.ctx.currentTime;
    this.lowFilter.gain.setTargetAtTime(bass, now, 0.02);
    this.midFilter.gain.setTargetAtTime(mid, now, 0.02);
    this.highFilter.gain.setTargetAtTime(air, now, 0.02);
  }

  public setStage(panX: number, distNorm: number, crossfeed = false): void {
    if (!this.ctx || !this.panner || !this.stageGain) return;
    const now = this.ctx.currentTime;
    // Bauer crossfeed gently narrows extreme hard-panning for natural headphone imaging
    const effectivePan = Math.max(-1, Math.min(1, crossfeed ? panX * 0.68 : panX));
    const gain = Math.max(0.35, Math.min(1.0, 1.0 - distNorm * 0.45));
    this.panner.pan.setTargetAtTime(effectivePan, now, 0.025);
    this.stageGain.gain.setTargetAtTime(gain, now, 0.025);
  }

  public triggerRelayClick(): void {
    if (!this.ctx || !this.running) return;
    const t = this.ctx.currentTime;
    const osc = this.ctx.createOscillator();
    const g = this.ctx.createGain();
    osc.type = "square";
    osc.frequency.setValueAtTime(1400, t);
    osc.frequency.exponentialRampToValueAtTime(240, t + 0.016);
    g.gain.setValueAtTime(0.14, t);
    g.gain.exponentialRampToValueAtTime(0.001, t + 0.018);
    osc.connect(g);
    g.connect(this.ctx.destination);
    osc.start(t);
    osc.stop(t + 0.02);
  }

  public triggerLatencyClick(delayMs: number, isUltra: boolean): void {
    const ctx = this.ensureContext();
    if (!ctx) return;
    if (ctx.state === "suspended") {
      ctx.resume().catch(() => {});
    }
    const t = ctx.currentTime + Math.max(0, delayMs) / 1000;
    const osc = ctx.createOscillator();
    const g = ctx.createGain();
    osc.type = isUltra ? "triangle" : "sine";
    osc.frequency.setValueAtTime(isUltra ? 1180 : 420, t);
    osc.frequency.exponentialRampToValueAtTime(isUltra ? 520 : 190, t + 0.045);
    g.gain.setValueAtTime(isUltra ? 0.24 : 0.18, t);
    g.gain.exponentialRampToValueAtTime(0.001, t + 0.055);
    osc.connect(g);
    g.connect(ctx.destination);
    osc.start(t);
    osc.stop(t + 0.06);
  }

  public getLiveLevels(): LiveAudioLevels | null {
    if (
      !this.running ||
      !this.ctx ||
      this.ctx.state !== "running" ||
      !this.analyserL ||
      !this.analyserR ||
      !this.analyserFFT
    ) {
      return null;
    }
    this.analyserL.getFloatTimeDomainData(this.timeBufL);
    this.analyserR.getFloatTimeDomainData(this.timeBufR);
    this.analyserFFT.getByteFrequencyData(this.fftBuf);

    let sumL = 0;
    let sumR = 0;
    for (let i = 0; i < this.timeBufL.length; i++) {
      sumL += this.timeBufL[i] * this.timeBufL[i];
      sumR += this.timeBufR[i] * this.timeBufR[i];
    }
    const rmsL = Math.sqrt(sumL / this.timeBufL.length);
    const rmsR = Math.sqrt(sumR / this.timeBufR.length);

    const dbL = 20 * Math.log10(Math.max(1e-4, rmsL * 2.4));
    const dbR = 20 * Math.log10(Math.max(1e-4, rmsR * 2.4));
    const avgDb = Math.max(-48, Math.min(-0.4, (dbL + dbR) * 0.5));

    return {
      leftNorm: Math.max(0, Math.min(1, (dbL + 48) / 48)),
      rightNorm: Math.max(0, Math.min(1, (dbR + 48) / 48)),
      dbfs: avgDb,
      fft: this.fftBuf,
    };
  }
}

export const dspEngine = new StudioDspEngine();
