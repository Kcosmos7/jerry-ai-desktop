# Ambient Animation Rendering Architecture Decision

**Date:** 2026-12-21

---

## Executive Summary

**SELECTED: Canvas 2D with Flow Field Particles**

**Rationale:** Best balance of visual fidelity, performance, maintainability, and reduced-motion support for the "Gemini-style fluid organic" aesthetic. WebGL adds significant complexity for marginal visual gain at this scope; CSS-only cannot achieve the fluid particle behavior required.

---

## Requirements Recap

From the initiative:
- **Idle:** slow organic swirling
- **Receiving:** brief visual reaction
- **Thinking:** pronounced layered movement
- **Searching:** distinct searching animation
- **Generating:** continuously evolving movement
- **Speaking:** responds to audio amplitude (RMS)
- **Completed:** eases back to idle
- **Error:** subtle distinct feedback
- **Constraints:** chat-area only, reacts to real events, prefers-reduced-motion, DPR-capped, <5% CPU idle / <15% active

---

## Approach Comparison

| Criterion | Canvas 2D | WebGL/WebGPU | CSS-only |
|-----------|-----------|--------------|----------|
| **Fluid organic motion** | ✅ Flow fields + particles | ✅ Shaders | ❌ Limited |
| **Audio-reactive** | ✅ JS RMS → particle params | ✅ Uniforms | ❌ No |
| **DPR handling** | ✅ `canvas.width = css * dpr` | ✅ Native | ✅ Native |
| **Reduced motion** | ✅ `prefers-reduced-motion` → static | ✅ `prefers-reduced-motion` | ✅ Native |
| **Performance (idle)** | ~1-2% CPU | ~0.5% GPU | ~0% |
| **Performance (active)** | ~5-10% CPU | ~2-5% GPU | N/A |
| **Code complexity** | ~300 LOC | ~800+ LOC (shaders + setup) | ~50 LOC |
| **Shader compilation** | N/A | Required | N/A |
| **Debugging** | DevTools 2D context | WebGL inspector | DevTools |
| **Maintainability** | High (single JS file) | Medium (JS + GLSL) | High |
| **Mobile/integrated GPU** | ✅ CPU fallback | ⚠️ Driver issues | ✅ |
| **Integration with Spectrum** | Complementary (different layer) | Separate WebGL context | Same CSS |

---

## Selected: Canvas 2D with Flow Field Particles

### Core Technique

**Flow Field (Curl Noise) + Particle System**

```javascript
// Perlin noise-based curl flow field
function curlNoise(x, y, z, time) {
    const eps = 0.01;
    const n = perlin3D(x, y, z);
    const nx = perlin3D(x + eps, y, z);
    const ny = perlin3D(x, y + eps, z);
    const nz = perlin3D(x, y, z + eps);
    return {
        x: (nz - nz) / eps,  // curl: ∇ × n
        y: (nx - nx) / eps,
        z: (ny - ny) / eps
    };
}

// Particle update
particle.velocity = lerp(particle.velocity, flowField(particle.pos), 0.1);
particle.pos.add(particle.velocity);
particle.life -= dt;
```

### Visual State Parameters

| State | Particles | Flow Speed | Color Palette | Special |
|-------|-----------|------------|---------------|---------|
| **idle** | 80 | 0.15 | `--spec-violet` → `--spec-blue` | Slow drift |
| **receiving** | 100 | 0.3 | `--spec-coral` pulse | Brief burst |
| **thinking** | 120 | 0.5 | `--spec-blue` → `--spec-violet` | Layered vortices |
| **searching** | 100 | 0.4 | `--spec-yellow` → `--spec-jade` | Radial pulses |
| **generating** | 150 | 0.7 | Full spectrum cycle | Continuous flow |
| **speaking** | 150 | Audio RMS × 2 | `--spec-coral` + amplitude | Amplitude-driven |
| **completed** | 80 | 0.2 | Fade to idle palette | Ease out |
| **error** | 60 | 0.1 | `--error` flash | Brief flash |

### Particle Properties

```javascript
class Particle {
    pos: {x, y}           // Canvas coordinates
    velocity: {x, y}      // Current velocity
    baseHue: number       // Base color (0-360)
    life: number          // 0-1, resets on death
    size: number          // 1-4px
    opacity: number       // 0.1-0.8
    layer: number         // 0-2 (depth for parallax)
}
```

### Flow Field Implementation

```javascript
class FlowField {
    cols, rows: number
    resolution: number    // Grid cell size (e.g., 40px)
    field: Float32Array   // [cols * rows * 2] for x,y vectors
    time: number
    zOffset: number       // For 3D noise evolution

    update(dt, speed) {
        this.time += dt * speed;
        this.zOffset += dt * 0.05;
        // Recompute curl noise vectors
    }

    getVector(x, y) {
        // Bilinear interpolation from grid
    }
}
```

---

## Module Structure

```
web/ambient/
├── ambient.js          # Main module: attach(host) → { setState, destroy }
├── ambient.css         # Styles (host container, canvas, reduced-motion)
├── particles.js        # Particle class + update logic
├── flowfield.js        # Flow field (curl noise)
├── perlin.js           # Perlin noise implementation
├── audio.js            # Audio RMS analysis (shared with voice.js)
└── states.js           # State parameter definitions
```

### API Contract

```javascript
// ambient.js
export function attach(hostElement) {
    // Create canvas, append to host
    // Start render loop
    // Return controller:
    return {
        setState(stateName),      // 'idle' | 'receiving' | 'thinking' | 'searching' | 'generating' | 'speaking' | 'completed' | 'error'
        setAudioAmplitude(rms),   // 0-1 normalized RMS
        setIntensity(level),      // 'subtle' | 'normal' | 'expressive'
        destroy()                 // Cleanup: cancel RAF, remove canvas
    };
}
```

---

## Integration with Existing Spectrum

### Coexistence Strategy

| Spectrum (existing) | Ambient (new) |
|---------------------|---------------|
| Composer rim | Chat area background |
| Welcome/empty state | Chat area during conversation |
| Gate unlock card | — |
| **States:** idle, thinking, generating, completed, error | **States:** idle, receiving, thinking, searching, generating, speaking, completed, error |
| **Triggers:** real events via `app.js` | **Triggers:** real events via `app.js` |

**Key difference:** Spectrum is decorative accent (rim, backgrounds); Ambient is immersive chat-area atmosphere.

### Shared Infrastructure

- Both respect `prefers-reduced-motion`
- Both pause on `visibilitychange` + `IntersectionObserver`
- Both use design tokens (`--spec-*`, `--t-*`)
- Both pause when tab hidden / off-screen

---

## Reduced Motion Strategy

```css
/* ambient.css */
@media (prefers-reduced-motion: reduce) {
    #ambient-canvas {
        display: none;  /* Or show single static frame */
    }
    .ambient-host::before {
        /* Static gradient fallback matching current state */
        content: "";
        position: absolute;
        inset: 0;
        background: var(--ambient-static-gradient);
        pointer-events: none;
    }
}
```

```javascript
// ambient.js - reduced motion check
const prefersReduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
if (prefersReduced) {
    // Render single static frame per state change, no animation loop
    renderStaticFrame(state);
    return controller; // No RAF loop
}
```

---

## Performance Budget

| Metric | Target | Measurement |
|--------|--------|-------------|
| **Idle CPU** | < 2% | Chrome DevTools Performance |
| **Active CPU** | < 10% | Chrome DevTools Performance |
| **Memory** | < 20 MB | Chrome DevTools Memory |
| **Frame time (idle)** | < 4 ms | `requestAnimationFrame` callback |
| **Frame time (active)** | < 8 ms | `requestAnimationFrame` callback |
| **DPR scaling** | 1x / 2x | `window.devicePixelRatio` |
| **Particle count (max)** | 150 | `speaking`/`generating` states |

### Optimization Techniques

1. **Object pooling** — Reuse particle objects, no allocation in hot path
2. **Typed arrays** — `Float32Array` for positions, velocities
3. **Offscreen canvas** — Render to OffscreenCanvas, transfer to main (if worker)
4. **Dirty rects** — Only redraw changed regions (complex, optional)
5. **Resolution scaling** — Render at 0.5x CSS pixels on high DPR, upscale
6. **RAF throttling** — 30fps cap for idle, 60fps for active

---

## DPR Handling

```javascript
function resizeCanvas() {
    const dpr = Math.min(window.devicePixelRatio, 2); // Cap at 2x
    const rect = host.getBoundingClientRect();
    canvas.width = rect.width * dpr;
    canvas.height = rect.height * dpr;
    canvas.style.width = rect.width + 'px';
    canvas.style.height = rect.height + 'px';
    ctx.scale(dpr, dpr);
    // Flow field resolution in CSS pixels (not device pixels)
}
```

---

## Event Integration (Real Events Only)

```javascript
// In app.js - dispatch real events
function dispatchAmbientEvent(state) {
    window.dispatchEvent(new CustomEvent('ambient:state', { detail: { state } }));
}

// State mapping from app events:
// send message → 'receiving' → 'thinking'
// search_start → 'searching'
// first_token → 'generating'
// tts_start → 'speaking' (with audio RMS)
// tts_end / generation_complete → 'completed' → 'idle'
// error / stop → 'error' → 'idle'

// No simulated states. Ever.
```

---

## Audio-Reactive Implementation

```javascript
// audio.js - shared with voice.js
export function createAudioAnalyzer(audioContext) {
    const analyser = audioContext.createAnalyser();
    analyser.fftSize = 256;
    analyser.smoothingTimeConstant = 0.8;
    
    const dataArray = new Uint8Array(analyser.frequencyBinCount);
    
    return {
        analyser,
        getRMS() {
            analyser.getByteFrequencyData(dataArray);
            // Compute RMS from frequency bins
            let sum = 0;
            for (let i = 0; i < dataArray.length; i++) {
                sum += dataArray[i] * dataArray[i];
            }
            return Math.sqrt(sum / dataArray.length) / 255; // 0-1
        },
        connectSource(source) {
            source.connect(analyser);
        }
    };
}
```

---

## Binding Decision

| Decision | Value |
|----------|-------|
| **Rendering** | Canvas 2D (OffscreenCanvas optional) |
| **Technique** | Curl noise flow field + particle system |
| **Particle count** | 80-150 (state-dependent) |
| **Flow field** | Curl noise (3D Perlin, z-time evolution) |
| **Color system** | Design tokens (`--spec-*`, `--accent-*`) |
| **Reduced motion** | Static frame per state, no animation loop |
| **DPR** | Cap at 2x, render at CSS resolution |
| **Pause conditions** | `visibilitychange`, `IntersectionObserver`, `prefers-reduced-motion` |
| **Audio reactive** | RMS from `AnalyserNode` → particle velocity/color |
| **Module location** | `web/ambient/` (follows `spectrum.js` pattern) |
| **Integration** | `attach(hostEl)` called from `app.js` boot |

---

## Open Questions / Risks

| Risk | Mitigation |
|------|------------|
| CPU budget exceeded | Particle pooling, resolution scaling, RAF throttling |
| Perlin noise performance | Precompute noise texture, or use simplex noise |
| Memory leaks | Object pooling, explicit `destroy()` |
| Safari Canvas performance | Test on WebKit; fallback to reduced particle count |
| Audio context suspension | Resume on user interaction (required by browsers) |
| Integration with Spectrum | Different host elements, no z-index conflict |

---

## Next Steps

1. ✅ **Rendering decision documented** — Canvas 2D with flow field
2. ⏳ **Prototype** — Minimal Canvas 2D flow field in `/tmp/ambient-proto/`
3. ⏳ **Implement `web/ambient/` module** — Following `spectrum.js` pattern
4. ⏳ **Integrate with `app.js`** — Event dispatch from real app events
5. ⏳ **Add `ambient.css`** — Tokens, reduced-motion, host styling
6. ⏳ **Playwright tests** — State transitions, reduced motion, performance

---

## Appendix: Perlin Noise Implementation

```javascript
// Minimal 3D Perlin noise for curl noise
class PerlinNoise {
    constructor(seed = 0) {
        this.perm = new Uint8Array(512);
        this.grad3 = new Float32Array([
            1,1,0, -1,1,0, 1,-1,0, -1,-1,0,
            1,0,1, -1,0,1, 1,0,-1, -1,0,-1,
            0,1,1, 0,-1,1, 0,1,-1, 0,-1,-1
        ]);
        // Seed permutation table
        for (let i = 0; i < 256; i++) this.perm[i] = i;
        // Fisher-Yates shuffle with seed
        for (let i = 255; i > 0; i--) {
            const j = Math.floor(seededRandom() * (i + 1));
            [this.perm[i], this.perm[j]] = [this.perm[j], this.perm[i]];
        }
        for (let i = 0; i < 256; i++) this.perm[i + 256] = this.perm[i];
    }

    noise3D(x, y, z) {
        // Standard Perlin noise implementation
        // ... (standard implementation)
    }
}
```

---

## Appendix: State Parameter Table (Design Tokens)

```css
/* tokens.css additions for ambient */
--ambient-particle-count-idle: 80;
--ambient-particle-count-thinking: 120;
--ambient-particle-count-generating: 150;
--ambient-particle-count-speaking: 150;

--ambient-flow-speed-idle: 0.15;
--ambient-flow-speed-thinking: 0.5;
--ambient-flow-speed-generating: 0.7;
--ambient-flow-speed-speaking: 1.0; /* multiplied by audio RMS */

--ambient-palette-idle: var(--spec-violet), var(--spec-blue);
--ambient-palette-thinking: var(--spec-blue), var(--spec-violet);
--ambient-palette-generating: var(--spec-coral), var(--spec-blue), var(--spec-violet), var(--spec-yellow), var(--spec-jade);
--ambient-palette-searching: var(--spec-yellow), var(--spec-jade);
--ambient-palette-speaking: var(--spec-coral);
--ambient-palette-error: var(--error);
```