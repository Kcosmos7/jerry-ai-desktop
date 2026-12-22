# Phonon 31M Dependency Audit

**Date:** 2026-12-21
**Source:** `https://github.com/gradium-ai/xn-ptts` (v0.10.0)

---

## Executive Summary

**Runtime Decision: Native Rust via `ptts` crate (candle/xn backend)**

Phonon 31M is **natively implementable in Rust** via the `ptts` crate from the `xn-ptts` workspace. No Python service, no WASM, no FFI layer required. The entire inference pipeline (tokenization → flow matching → Mimi decoding) is implemented in pure Rust using the `xn` tensor framework (candle-based).

---

## Asset Inventory

### Required Model Assets (from `gradium/phonon-31m-en`)

| Asset | Path | Size | Purpose |
|-------|------|------|---------|
| **Model weights** | `model.q8.gguf` (64.5 MB) OR `model.safetensors` | ~65 MB | Main TTS model (quantized GGUF recommended) |
| **Mimi codec weights** | Embedded in model file | Included | Audio codec (encoder/decoder) |
| **Speaker encoder** | Embedded in model file | Included | Voice conditioning encoder |
| **Tokenizer** | `tokenizer.model` (SentencePiece) | ~1 MB | Text tokenization |
| **Tokenizer config** | `tokenizer_config.json`, `tokenizer.json` | <100 KB | Tokenizer configuration |
| **Config** | `config.json` | <10 KB | Model architecture config |
| **Default voice** | `default-voice.safetensors` | ~250 KB | Built-in voice |
| **Voice catalog** | `hf://gradium/phonon-voices@48cc4f3` | External | Additional voices |

**Total bundle size (quantized):** ~65 MB model + 1 MB tokenizer + 250 KB default voice ≈ **66 MB**

### Optional Assets
| Asset | Source | Purpose |
|-------|--------|---------|
| Additional voices | `hf://gradium/phonon-voices` | Alternative voices |
| JerryV2 custom voice | `assets/voice/JerryV2.safetensors` | Jerry's custom voice |

---

## Runtime Architecture

### Core Crates (from `xn-ptts` workspace)

```
ptts (core TTS)
├── xn (tensor framework — candle backend)
├── tokenizers (Hugging Face tokenizers)
├── symphonia (audio decoding)
├── rubato (resampling)
├── safetensors (weight loading)
├── hf-hub (Hugging Face Hub downloads)
├── kaudio (audio I/O)
└── symphonia (audio decoding)
```

### Key Types & Flow

```rust
// Core TTS pipeline
pub struct TTS {
    model: TTSModel<B>,
    tokenizer: Tokenizer,
    mimi_enc: Option<MimiEnc<B>>,  // For voice cloning from audio
    mimi_dec: MimiDec<B>,           // Audio decoding
    speaker_proj: Option<Linear>,   // Voice projection
    voices: HashMap<String, Tensor>, // Loaded voice embeddings
}

// Main synthesis entry point
pub struct Synth {
    tts: TTS,
    voices: HashMap<String, Tensor>,
    sample_rate: u32,
}

// Main synthesis method
impl Synth {
    pub fn synth(&mut self, text: &str, voice: &str) -> Result<AudioBuffer>
    pub fn stream(&mut self, text: &str, voice: &str) -> Result<impl Stream<Item=AudioChunk>>
    pub fn add_voice_file(&mut self, name: &str, path: &Path) -> Result<()>
}
```

---

## Dependencies Breakdown

### Core Runtime Dependencies (Cargo.toml)

| Crate | Version | Purpose | License |
|-------|---------|---------|---------|
| `xn` | 0.2.16 | Tensor framework (candle) | Apache-2.0 / MIT |
| `tokenizers` | 0.23 | HF tokenizers | Apache-2.0 |
| `safetensors` | 0.7 | Weight loading | Apache-2.0 |
| `tokenizers` | 0.23 | HF tokenizers | Apache-2.0 |
| `symphonia` | 0.5.3 | Audio decoding | MIT |
| `rubato` | 0.15 | Sample rate conversion | MIT |
| `kaudio` | 0.3.0 | Audio I/O (CPAL) | Apache-2.0 / MIT |
| `hf-hub` | 1.0 | HF Hub downloads | Apache-2.0 |
| `safetensors` | 0.7 | Weight format | Apache-2.0 |
| `tokenizers` | 0.23 | Tokenization | Apache-2.0 |
| `candle-core` | (via xn) | Tensor ops | Apache-2.0 |
| `candle-nn` | (via xn) | Neural net layers | Apache-2.0 |
| `half` | 2.7 | bfloat16/float16 | Apache-2.0 / MIT |

### Optional Features (ptts crate)

| Feature | Enables | Required For |
|---------|---------|--------------|
| `audio` | `symphonia`, `rubato` | Audio decoding, voice cloning from audio |
| `hf` | `hf-hub` | HF Hub downloads |
| `cli` | `clap`, `anyhow` | CLI binary |
| `cuda` | `xn/cuda` | CUDA acceleration |
| `metal` | `xn/metal` | Apple Metal |
| `vulkan` | `xn/vulkan` | Vulkan compute |
| `webgpu` | `xn/webgpu` | WebGPU |

**Jerry's required features:** `audio`, `hf` (for voice cloning + HF downloads)

---

## Voice System Deep Dive

### Voice Formats Supported

1. **Precomputed embedding (`emb`)** — `[T, dim]` or `[1, T, dim]`
   - Fastest, no speaker encoder needed
   - Created by `create_voice` example

2. **Speaker latents (`speaker_wavs`)** — `[C, T]` or `[1, C, T]`
   - Raw Mimi latents from speaker encoder
   - Requires `speaker_proj` in checkpoint
   - **JerryV2 uses this format**

### Voice Loading Flow

```
Voice file (.safetensors)
    │
    ├─ Contains `emb` tensor → Use directly as embedding
    │
    └─ Contains `speaker_wavs` → Transpose [1,C,T]→[1,T,C]
                                  │
                                  └─ Project via `speaker_proj` (Linear)
                                    │
                                    └─ Requires checkpoint's `flow_lm.speaker_proj_weight`
```

### Voice Embedding Shape

- **Output:** `[1, T, d_model]` where `d_model = 512` (flow LM width)
- **Time dimension T:** Variable (depends on audio duration)
- **For JerryV2:** `speaker_wavs` is `[1, 512, 125]` → transpose → `[1, 125, 512]` → project → `[1, 125, 512]`

---

## Model Checkpoint Details

### Phonon 31M Config Highlights

```json
{
  "flow_lm": {
    "d_model": 512,
    "num_heads": 8,
    "num_layers": 6,
    "dim_feedforward": 2048,
    "flow_depth": 6
  },
  "mimi": {
    "sample_rate": 24000,
    "frame_rate": 12.5,
    "dimension": 512,
    "ratios": [6, 5, 4]
  },
  "speaker_mimi": {
    "encoder_latent_dim": 512,  // ← JerryV2's 512 channels match this!
    "ratios": [8, 6, 5, 4]
  },
  "embeddings_ext": ["ba7a5a45@300"],
  "conditioners": [
    {"type": "lut", "name": "num_speakers", "lut": {"n_bins": 31, "dim": 16}},
    {"type": "continuous", "name": "duration_delta", "continuous": {"scale_factor": 1000.0, "dim": 128}}
  ],
  "fuser": {
    "sum": ["num_speakers", "duration_delta"],
    "prepend": ["transcript_in_segment", "speaker_wavs"]
  }
}
```

**Critical compatibility notes:**
- ✅ `speaker_mimi.encoder_latent_dim = 512` matches JerryV2's 512 channels
- ✅ `embeddings_ext = ["ba7a5a45@300"]` matches JerryV2 metadata `sig: ba7a5a45, epoch: 300`
- ✅ `fuser.prepend` includes `speaker_wavs` — voice conditioning is supported
- ✅ Model has `speaker_mimi` encoder for audio→latents (voice cloning from audio)

---

## Licensing

| Component | License |
|-----------|---------|
| `xn-ptts` (runtime) | MIT OR Apache-2.0 |
| Phonon 31M model | Apache-2.0 |
| Phonon 31M weights | Apache-2.0 |
| `ptts` Python package | MIT OR Apache-2.0 |
| JerryV2 voice asset | **PENDING VERIFICATION** |

**All runtime dependencies are permissive (MIT/Apache-2.0).** No GPL or copyleft dependencies.

---

## Integration Architecture for Jerry

### Recommended Approach: Native Rust `ptts` Crate

```toml
# Cargo.toml additions
[dependencies]
ptts = { path = "../vendor/xn-ptts/ptts", features = ["audio", "hf"] }
# OR when published: ptts = { version = "0.10", features = ["audio", "hf"] }
```

### Jerry Voice Module Structure

```
src-tauri/src/voice/
├── mod.rs           # Public API: synthesize(), stream(), VoiceManager
├── synth.rs         # Phonon Synth wrapper
├── assets.rs        # Asset management (model, voices, tokenizer)
├── playback.rs      # Audio playback (CPAL/kaudio)
└── error.rs         # VoiceError types
```

### Asset Management Strategy

| Asset | Strategy |
|-------|----------|
| Model (GGUF) | Download at first-run (Task 5 infra), ~65 MB |
| Tokenizer | Bundled in binary (~1 MB) |
| Default voice | Bundled (~250 KB) |
| JerryV2 voice | Bundled (~256 KB) — **move to `assets/voice/`** |
| Additional voices | Download on-demand from catalog |

---

## Binding Decisions

| Decision | Value |
|----------|-------|
| **Runtime** | Native Rust `ptts` crate (candle/xn) |
| **Model format** | GGUF q8 (64.5 MB) — smaller, faster load |
| **Tokenization** | Built-in SentencePiece via `tokenizers` crate |
| **Audio output** | `kaudio` / `cpal` via `kaudio` crate |
| **Voice loading** | `ptts::Synth::add_voice_file()` at runtime |
| **JerryV2 integration** | Load as custom voice at startup |
| **Model download** | Reuse Task 5 infrastructure (HF Hub) |
| **Quantization** | q8 GGUF (64.5 MB) — balance of size/quality |

---

## Open Questions / Risks

| Risk | Mitigation |
|--------|------------|
| Model download size (65 MB) | Stream download with progress (Task 5 infra); optional bundle |
| Audio device errors | Graceful fallback, clear error messages |
| Voice compatibility | Verified: JerryV2 matches `speaker_wavs` format exactly |
| License of JerryV2 | **PENDING** — must verify before shipping |
| Audio device selection | Use `kaudio` device enumeration |
| Streaming synthesis | `ptts::Synth::stream()` returns async stream |

---

## Next Steps

1. ✅ **Dependency audit complete** — Documented above
2. ⏳ **Vendor `ptts` crate** or add as git submodule
3. ⏳ **Implement `src-tauri/src/voice/` module**
4. ⏳ **Integrate with Task 5 download infrastructure**
5. ⏳ **Implement audio playback via `kaudio`**
6. ⏳ **Add JerryV2 as default voice**

---

## Appendix: Key File References

| File | Purpose |
|------|---------|
| `ptts/src/lib.rs` | Main entry point, `Synth`, `TTS` |
| `ptts/src/synth.rs` | Synthesis pipeline, streaming |
| `ptts/src/loader.rs` | Voice/model loading |
| `ptts/src/conditioners.rs` | Voice conditioning |
| `ptts/src/voice_catalog.rs` | Voice catalog system |
| `ptts/src/loader.rs` | `load_voice_emb`, `load_speaker_proj` |
| `ptts/examples/create_voice.rs` | Voice creation CLI |
| `ptts/src/tts_model.rs` | Model architecture config |
| `ptts/src/checkpoint.rs` | Checkpoint loading |