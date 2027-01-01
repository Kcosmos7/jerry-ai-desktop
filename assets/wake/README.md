# Wake-word model

`hey_jerry.onnx` — the wake-word model for Voice Agent mode ("Hey Jerry").

- **Provenance:** trained by the project owner with the
  [livekit-wakeword](https://github.com/livekit/livekit-wakeword) training
  CLI (Google Colab, T4 GPU), phrase "hey jerry", English; 500 positives,
  500 confusables, hard negatives (hey terry/gerry/larry/perry),
  0.5 false-accepts-per-hour target. Training config: see
  `hey_jerry.yaml` alongside the owner's notes.
- **Licence:** Apache-2.0, owned by the project owner. This is a
  self-trained model — the CC BY-NC-SA restriction that bars bundling
  third-party pre-trained wake models (e.g. openWakeWord's) does not
  apply to this file.
- **Shipping:** embedded into the binary with `include_bytes!`
  (`src-tauri/src/voice/wake.rs`) and materialised into the app data dir
  (`voice/wake/hey_jerry.onnx`) on demand. Jerry never downloads it from
  a network.
- **Format:** livekit-wakeword **v2 streaming** model — 16 kHz, 80 ms
  frames (1280 samples). The v1 classifier shape is rejected at load.
  Retraining changes the file; an app update carrying a new model
  replaces the materialised copy when the embedded bytes change size.