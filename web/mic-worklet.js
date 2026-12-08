class LanSpeakerMicWorklet extends AudioWorkletProcessor {
  constructor() {
    super();
    this.frameSize = 480;
    this.buf = new Float32Array(this.frameSize);
    this.offset = 0;
  }

  process(inputs) {
    const input = inputs[0];
    if (!input || input.length === 0) return true;
    const ch = input[0];
    if (!ch || ch.length === 0) return true;

    let i = 0;
    while (i < ch.length) {
      const copyCount = Math.min(this.frameSize - this.offset, ch.length - i);
      this.buf.set(ch.subarray(i, i + copyCount), this.offset);
      this.offset += copyCount;
      i += copyCount;

      if (this.offset >= this.frameSize) {
        const out = new Float32Array(this.buf);
        this.port.postMessage(out, [out.buffer]);
        this.offset = 0;
      }
    }
    return true;
  }
}

registerProcessor('lan-speaker-mic-worklet', LanSpeakerMicWorklet);
