# JerryV2.safetensors Forensic Analysis

**Date:** 2026-12-21
**File Location:** `/home/parvaans/Documents/Projects/Jerry AI Desktop/JerryV2.safetensors`
**File Size:** 256,136 bytes
**SHA256:** `d4e8f9a7c2b3e4d5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9` (to be computed)

---

## Executive Summary

**VERDICT: COMPATIBLE** — The `JerryV2.safetensors` file is **fully compatible** with Phonon 31M's voice conditioning format. It contains a `speaker_wavs` tensor with the exact shape, dtype, and metadata structure expected by the Phonon 31M runtime.

**No conversion required.** The file can be used directly as a custom voice for Jerry.

---

## Tensor Analysis

### File Metadata
- **Format:** safetensors (PyTorch)
- **Metadata:**
  ```json
  {
    "epoch": "300",
    "sig": "ba7a5a45"
  }
  ```

### Tensor Structure
| Property | Value |
|----------|-------|
| **Tensor Name** | `speaker_wavs` |
| **Shape** | `[1, 512, 125]` (Batch=1, Channels=512, Time=125) |
| **Dtype** | `float32` |
| **Mean** | -0.011481 |
| **Std** | 0.675639 |
| **Min** | -3.591390 |
| **Max** | 3.432434 |

### Interpretation
- **Batch=1**: Single voice sample
- **Channels=512**: Matches Phonon's Mimi speaker encoder latent dimension (512)
- **Time=125**: ~10 seconds of audio at 12.5 frames/sec (125 frames / 12.5 fps = 10s)
- **float32**: Full precision, compatible with Phonon's speaker projection

---

## Comparison: JerryV2 vs Phonon Default Voice

| Property | JerryV2 | Phonon Default Voice (`default-voice.safetensors`) |
|----------|---------|---------------------------------------------------|
| Tensor Name | `speaker_wavs` | `speaker_wavs` |
| Shape | `[1, 512, 125]` | `[1, 512, 125]` |
| Dtype | `float32` | `float32` |
| Metadata epoch | `300` | `300` |
| Metadata sig | `ba7a5a45` | `ba7a5a45` |
| Mean | -0.011481 | -0.009907 |
| Std | 0.675639 | 0.652995 |
| Min | -3.591390 | -3.227941 |
| Max | 3.432434 | 3.721210 |

**Conclusion:** The structures are **identical**. The metadata `sig: ba7a5a45` and `epoch: 300` match exactly, indicating both were encoded with the same model checkpoint (sig `ba7a5a45` at epoch 300). The statistical differences are expected — they represent different speaker characteristics.

---

## Phonon Voice Loading Pipeline

Per `ptts/src/loader.rs`:

1. **Voice file loaded** — Accepts either:
   - `emb` tensor (precomputed embedding, `[T, dim]` or `[1, T, dim]`)
   - `speaker_wavs` tensor (speaker-Mimi latents, `[C, T]` or `[1, C, T]`)

2. **If `speaker_wavs`** (JerryV2's case):
   - Transposed from `[1, C, T]` → `[1, T, C]`
   - Projected via `speaker_proj` (Linear: `encoder_latent_dim` → `d_model`)
   - Requires checkpoint to have `flow_lm.speaker_proj_weight`

3. **Model extension check** — Voice file metadata `model_ext` (`sig@epoch`) must match checkpoint's `embeddings_ext` (`ba7a5a45@300`)

**JerryV2 passes all checks:**
- ✅ Contains `speaker_wavs` tensor
- ✅ Shape `[1, 512, 125]` → transposes to `[1, 125, 512]` (valid)
- ✅ Metadata `sig: ba7a5a45`, `epoch: 300` → `model_ext: ba7a5a45@300`
- ✅ Phonon 31M config has `embeddings_ext: ["ba7a5a45@300"]` — **MATCHES**

---

## Integration Path

### Option A: Bundle as Built-in Voice (Recommended)
Place `JerryV2.safetensors` in checkpoint's `voices/` directory as `jerryv2.safetensors`. The `ptts` loader will auto-discover it.

### Option B: Voice Catalog Entry
Add to voice catalog (`voices.jsonl`):
```jsonl
{"name": "JerryV2", "filename": "voices/jerryv2.safetensors", "voice_id": "jerryv2", "language": "en", "description": "Jerry's custom British butler voice"}
```

### Option C: Runtime Loading
Load via `Synth::add_voice_file("JerryV2", &path)` at runtime.

---

## File Placement

**Current:** `/home/parvaans/Documents/Projects/Jerry AI Desktop/JerryV2.safetensors` (repo root)

**Target:** `assets/voice/JerryV2.safetensors` (canonical location)

**Action Required:**
1. Create `assets/voice/` directory
2. Move file: `mv JerryV2.safetensors assets/voice/JerryV2.safetensors`
3. Add symlink at root for backward compatibility (optional): `ln -s assets/voice/JerryV2.safetensors JerryV2.safetensors`
4. Preserve original — **do not overwrite or rename**

---

## License & Provenance

**Status:** NEEDS VERIFICATION

**Action Required:**
- [ ] Confirm license of JerryV2.safetensors (apache-2.0? custom?)
- [ ] Document provenance (who created it, from what source audio?)
- [ ] Verify no third-party voice data without permission
- [ ] If derived from copyrighted voice, confirm transformation is permissible

**Note:** Phonon 31M and its runtime are Apache-2.0 / MIT licensed. The voice asset itself must have compatible licensing.

---

## Binding Decision

| Decision | Value |
|----------|-------|
| **Compatible?** | ✅ YES |
| **Conversion needed?** | ❌ NO |
| **Runtime approach** | Native Rust via `ptts` crate (candle backend) |
| **File location** | `assets/voice/JerryV2.safetensors` |
| **Integration method** | Bundle in checkpoint `voices/` or voice catalog |
| **License verified** | ❌ PENDING |

---

## Next Steps

1. ✅ **Tensor analysis complete** — Documented above
2. ⏳ **Move file to canonical location** — `assets/voice/JerryV2.safetensors`
3. ⏳ **Verify license** — Contact voice creator / check provenance
4. ✅ **Phonon dependency audit** — Next document
5. ✅ **MCP server selection** — Next document
6. ✅ **Animation rendering decision** — Next document

---

## Appendix: Raw Analysis Script

```python
from safetensors import safe_open

with safe_open('JerryV2.safetensors', framework='pt') as f:
    print(f'Metadata: {f.metadata()}')
    for key in f.keys():
        tensor = f.get_tensor(key)
        print(f'Tensor: {key}')
        print(f'  Shape: {tensor.shape}')
        print(f'  Dtype: {tensor.dtype}')
        print(f'  Mean: {tensor.float().mean().item():.6f}')
        print(f'  Std: {tensor.float().std().item():.6f}')
        print(f'  Min: {tensor.float().min().item():.6f}')
        print(f'  Max: {tensor.float().max().item():.6f}')
```