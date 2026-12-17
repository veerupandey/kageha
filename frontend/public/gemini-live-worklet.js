// Capture 20 ms PCM blocks on the audio thread. LiveBar handles playback and transport.
class GeminiLiveCaptureProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this._chunkSize = Math.round(sampleRate * 0.02);
    this._buffer = new Float32Array(this._chunkSize);
    this._writeIndex = 0;
  }

  process(inputs) {
    const input = inputs[0];
    const channel = input && input[0];
    if (!channel || channel.length === 0) {
      return true;
    }
    for (let i = 0; i < channel.length; i++) {
      this._buffer[this._writeIndex++] = channel[i];
      if (this._writeIndex >= this._chunkSize) {
        // Transfer ownership of the underlying buffer to the main thread
        // (zero-copy) and allocate a fresh one to keep filling.
        this.port.postMessage(this._buffer, [this._buffer.buffer]);
        this._buffer = new Float32Array(this._chunkSize);
        this._writeIndex = 0;
      }
    }
    return true;
  }
}

registerProcessor("gemini-live-capture", GeminiLiveCaptureProcessor);
