/* LanSpeaker Hi-Fi Continuous Stereo Ring-Buffer AudioWorkletProcessor */
const CAP = 65536;
const MASK = CAP - 1;

function hermite4(y0, y1, y2, y3, t) {
  const c0 = y1;
  const c1 = 0.5 * (y2 - y0);
  const c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
  const c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
  return ((c3 * t + c2) * t + c1) * t + c0;
}

function softLimit(x) {
  const a = Math.abs(x);
  if (a <= 0.95) return x;
  const excess = a - 0.95;
  const limited = 0.95 + 0.049 * Math.tanh(excess / 0.049);
  return x < 0 ? -limited : limited;
}

class LanSpeakerWorklet extends AudioWorkletProcessor {
  constructor() {
    super();
    this.ringL = new Float32Array(CAP);
    this.ringR = new Float32Array(CAP);
    this.writeIdx = 4;
    this.readPos = 4.0;
    this.started = false;
    this.fadeIn = 256;
    this.fadeStartL = 0.0;
    this.fadeStartR = 0.0;
    this.lastL = 0.0;
    this.lastR = 0.0;
    this.lastSeq = -1;
    this.lastWriteL = 0.0;
    this.lastWriteR = 0.0;

    this.streamSampleRate = 48000;
    this.desiredAvailFrames = 2400; // ~50ms default
    this.channelMode = 'stereo';
    this.volume = 1.0;
    this.muted = false;
    this.curGain = 1.0;

    this.smoothedErrMs = 0.0;
    this.adaptiveExtraMs = 0.0;
    this.stableSamples = 0;
    this.underruns = 0;
    this.ticks = 0;

    this.port.onmessage = (ev) => {
      const msg = ev.data;
      if (!msg) return;
      if (msg.type === 'cfg') {
        if (typeof msg.channelMode === 'string') this.channelMode = msg.channelMode;
        if (typeof msg.volume === 'number') this.volume = msg.volume;
        if (typeof msg.muted === 'boolean') this.muted = msg.muted;
        if (typeof msg.desiredAvailFrames === 'number') {
          this.desiredAvailFrames = Math.max(480, Math.min(16000, msg.desiredAvailFrames));
        }
        return;
      }
      if (msg.type === 'reset') {
        this.ringL.fill(0);
        this.ringR.fill(0);
        this.writeIdx = 4;
        this.readPos = 4.0;
        this.started = false;
        this.fadeIn = 256;
        this.fadeStartL = 0.0;
        this.fadeStartR = 0.0;
        this.lastL = 0.0;
        this.lastR = 0.0;
        this.lastSeq = -1;
        this.lastWriteL = 0.0;
        this.lastWriteR = 0.0;
        this.smoothedErrMs = 0.0;
        this.adaptiveExtraMs = 0.0;
        this.stableSamples = 0;
        return;
      }
      if (msg.type === 'pcm' && msg.samples) {
        if (typeof msg.streamSampleRate === 'number' && msg.streamSampleRate > 0) {
          this.streamSampleRate = msg.streamSampleRate;
        }
        if (typeof msg.desiredAvailFrames === 'number') {
          this.desiredAvailFrames = Math.max(480, Math.min(16000, msg.desiredAvailFrames));
        }
        const samples = msg.samples;
        const frames = samples.length >> 1;
        if (frames <= 0) return;

        let avail = this.writeIdx - this.readPos;
        if (msg.streamResume && avail < 128) {
          this.readPos = this.writeIdx;
          this.started = false;
          this._startFade();
          avail = 0;
        }
        if (avail + frames >= CAP - 256) {
          this.readPos = Math.max(4, this.writeIdx - Math.round(this.desiredAvailFrames));
          this._startFade();
        }

        const seq = msg.seq;
        const hasGap = typeof seq === 'number' && this.lastSeq >= 0 && seq !== ((this.lastSeq + 1) >>> 0);
        const spliceLen = hasGap ? Math.min(48, frames) : 0;
        for (let i = 0; i < frames; i++) {
          let l = samples[i * 2];
          let r = samples[i * 2 + 1];
          if (!Number.isFinite(l)) l = 0.0;
          if (!Number.isFinite(r)) r = 0.0;
          if (i < spliceLen) {
            const t = (i + 1) / spliceLen;
            l = this.lastWriteL * (1.0 - t) + l * t;
            r = this.lastWriteR * (1.0 - t) + r * t;
          }
          const idx = this.writeIdx & MASK;
          this.ringL[idx] = l;
          this.ringR[idx] = r;
          this.lastWriteL = l;
          this.lastWriteR = r;
          this.writeIdx++;
        }
        if (typeof seq === 'number') this.lastSeq = seq;

        const minSafe = Math.round(this.streamSampleRate * 0.025);
        const effDesired = Math.max(
          minSafe,
          Math.min(
            Math.round(this.streamSampleRate * 0.26),
            this.desiredAvailFrames + Math.round((this.adaptiveExtraMs / 1000.0) * this.streamSampleRate)
          )
        );
        avail = this.writeIdx - this.readPos;
        const maxSafe = effDesired + this.streamSampleRate * 0.12;
        if (this.started && avail > maxSafe) {
          this.readPos = this.writeIdx - Math.round(effDesired);
          this._startFade();
        }
      }
    };
  }

  _startFade() {
    this.fadeStartL = this.lastL;
    this.fadeStartR = this.lastR;
    this.fadeIn = 0;
  }

  process(_, outputs) {
    const out = outputs[0];
    if (!out || out.length === 0) return true;
    const outL = out[0];
    const outR = out.length > 1 ? out[1] : out[0];
    const n = outL.length;

    let avail = this.writeIdx - this.readPos;
    const minSafe = Math.round(this.streamSampleRate * 0.025);
    const effDesired = Math.max(
      minSafe,
      Math.min(
        Math.round(this.streamSampleRate * 0.26),
        this.desiredAvailFrames + Math.round((this.adaptiveExtraMs / 1000.0) * this.streamSampleRate)
      )
    );
    const startThreshold = Math.max(minSafe, Math.round(effDesired * 0.9));

    if (!this.started) {
      if (avail >= startThreshold) {
        this.started = true;
        this._startFade();
        this.smoothedErrMs = 0.0;
      } else {
        for (let i = 0; i < n; i++) {
          this.lastL *= 0.92;
          this.lastR *= 0.92;
          outL[i] = this.lastL;
          outR[i] = this.lastR;
        }
        this._maybePostStats(avail);
        return true;
      }
    }

    const errFrames = avail - effDesired;
    const errMs = (errFrames / this.streamSampleRate) * 1000.0;
    this.smoothedErrMs = this.smoothedErrMs * 0.985 + errMs * 0.015;

    let adj = 1.0;
    if (Math.abs(this.smoothedErrMs) > 6.0) {
      adj = Math.min(1.004, Math.max(0.996, 1.0 + this.smoothedErrMs * 0.00025));
    }

    this.stableSamples += n;
    if (this.stableSamples > sampleRate * 10 && this.adaptiveExtraMs > 0) {
      this.adaptiveExtraMs = Math.max(0, this.adaptiveExtraMs - (n / sampleRate) * 0.25);
    }

    const step = (this.streamSampleRate / sampleRate) * adj;
    const exact1to1 = step === 1.0 && Math.abs(this.readPos - Math.round(this.readPos)) < 1e-6;
    const targetGain = this.muted ? 0.0 : this.volume;
    const mode = this.channelMode;

    for (let i = 0; i < n; i++) {
      if (this.writeIdx - this.readPos < 6) {
        this.started = false;
        this.underruns++;
        this.adaptiveExtraMs = Math.min(45, this.adaptiveExtraMs + 10);
        this.stableSamples = 0;
        for (let j = i; j < n; j++) {
          this.lastL *= 0.92;
          this.lastR *= 0.92;
          outL[j] = this.lastL;
          outR[j] = this.lastR;
        }
        break;
      }

      let l, r;
      if (exact1to1) {
        const idx = Math.round(this.readPos) & MASK;
        l = this.ringL[idx];
        r = this.ringR[idx];
        this.readPos = Math.round(this.readPos) + 1;
      } else {
        const i0 = Math.floor(this.readPos);
        const t = this.readPos - i0;
        l = hermite4(
          this.ringL[(i0 - 1) & MASK],
          this.ringL[i0 & MASK],
          this.ringL[(i0 + 1) & MASK],
          this.ringL[(i0 + 2) & MASK],
          t
        );
        r = hermite4(
          this.ringR[(i0 - 1) & MASK],
          this.ringR[i0 & MASK],
          this.ringR[(i0 + 1) & MASK],
          this.ringR[(i0 + 2) & MASK],
          t
        );
        this.readPos += step;
      }

      let ol, or;
      if (mode === 'left') {
        ol = l;
        or = l;
      } else if (mode === 'right') {
        ol = r;
        or = r;
      } else if (mode === 'mono') {
        const m = (l + r) * 0.5;
        ol = m;
        or = m;
      } else {
        ol = l;
        or = r;
      }

      this.curGain += (targetGain - this.curGain) * 0.005;
      ol *= this.curGain;
      or *= this.curGain;

      if (this.fadeIn < 256) {
        const f = 0.5 - 0.5 * Math.cos(Math.PI * (this.fadeIn / 256.0));
        ol = this.fadeStartL * (1.0 - f) + ol * f;
        or = this.fadeStartR * (1.0 - f) + or * f;
        this.fadeIn++;
      }

      ol = softLimit(ol);
      or = softLimit(or);
      this.lastL = ol;
      this.lastR = or;
      outL[i] = ol;
      outR[i] = or;
    }

    this._maybePostStats(this.writeIdx - this.readPos);
    return true;
  }

  _maybePostStats(avail) {
    if (++this.ticks >= 40) {
      this.ticks = 0;
      const bufferMs = Math.max(0, (avail / this.streamSampleRate) * 1000.0);
      this.port.postMessage({
        bufferMs,
        driftMs: this.smoothedErrMs,
        underruns: this.underruns
      });
    }
  }
}

registerProcessor('lan-speaker-worklet', LanSpeakerWorklet);
