# Ambient Intelligence Architecture Contracts

**Date:** 2026-12-21

---

## Overview

This document defines the TypeScript/Rust interfaces and event flows for the Ambient Intelligence initiative (Stages 7-15). All interfaces are designed for **real event-driven operation** — no simulated states.

---

## 1. Global Application State Machine

```typescript
// Shared between frontend and backend
type AppState =
    | 'Idle'
    | 'Receiving'       // User submitted message, awaiting processing
    | 'Thinking'        // LLM processing prompt (prefill)
    | 'Searching'       // Web search in progress
    | 'Generating'      // LLM streaming tokens
    | 'Speaking'        // TTS synthesizing + playing audio
    | 'Completed'       // Turn complete, settling to idle
    | 'Error';          // Error occurred, showing feedback

// State transitions (only valid transitions allowed)
const VALID_TRANSITIONS: Record<AppState, AppState[]> = {
    Idle: ['Receiving'],
    Receiving: ['Thinking', 'Error'],
    Thinking: ['Searching', 'Generating', 'Error'],
    Searching: ['Thinking', 'Error'],
    Generating: ['Speaking', 'Completed', 'Error'],
    Speaking: ['Completed', 'Error'],
    Completed: ['Idle'],
    Error: ['Idle'],
};
```

### Frontend State Manager (`web/app.js`)

```javascript
// Central state authority
const AppStateManager = {
    current: 'Idle',
    
    transition(newState) {
        if (!VALID_TRANSITIONS[this.current].includes(newState)) {
            console.warn(`Invalid transition: ${this.current} → ${newState}`);
            return false;
        }
        const old = this.current;
        this.current = newState;
        this.notify(old, newState);
        return true;
    },
    
    notify(from, to) {
        // Dispatch to all subscribers
        window.dispatchEvent(new CustomEvent('app:state', { 
            detail: { from, to, timestamp: Date.now() } 
        }));
        
        // Update UI indicators
        this.updateComposerState(to);
        this.updateAmbientState(to);
        this.updateStatsSidebar(to);
    }
};
```

---

## 2. Ambient Animation Contract

### Frontend Module (`web/ambient/ambient.js`)

```typescript
interface AmbientController {
    /** Set visual state — only valid AppState values accepted */
    setState(state: AppState): void;
    
    /** Set audio amplitude for 'speaking' state (0.0 - 1.0) */
    setAudioAmplitude(rms: number): void;
    
    /** Set visual intensity (affects particle count, motion magnitude) */
    setIntensity(intensity: 'subtle' | 'normal' | 'expressive'): void;
    
    /** Clean up: cancel RAF, remove canvas, release resources */
    destroy(): void;
}

/** Attach ambient animation to host element */
declare function attachAmbient(host: HTMLElement): AmbientController;
```

### State → Visual Parameter Mapping

| AppState | Ambient Visual State | Particle Count | Flow Speed | Palette |
|----------|---------------------|----------------|------------|---------|
| Idle | `idle` | 80 | 0.15 | violet→blue |
| Receiving | `receiving` | 100 | 0.3 | coral pulse |
| Thinking | `thinking` | 120 | 0.5 | blue→violet |
| Searching | `searching` | 100 | 0.4 | yellow→jade |
| Generating | `generating` | 150 | 0.7 | full spectrum |
| Speaking | `speaking` | 150 | audio×2 | coral+amplitude |
| Completed | `completed` | 80 | 0.2 | fade to idle |
| Error | `error` | 60 | 0.1 | error flash |

### Audio Amplitude Contract

```typescript
// Called by voice playback module at ~30fps
ambient.setAudioAmplitude(rms);  // 0.0 - 1.0 normalized RMS
// Maps to: particle velocity multiplier, color intensity, expansion factor
```

---

## 3. Voice Synthesis Contract (Rust)

### Tauri Commands (`src-tauri/src/voice/mod.rs`)

```rust
#[derive(Serialize, Deserialize)]
pub struct VoiceConfig {
    pub enabled: bool,
    pub default_voice: String,      // "builtin" | "JerryV2" | catalog name
    pub auto_play: bool,
    pub volume: f32,                // 0.0 - 1.0
    pub audio_device: Option<String>,
}

#[derive(Serialize)]
pub struct AudioBuffer {
    pub samples: Vec<f32>,          // Interleaved channels
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
}

#[derive(Deserialize)]
pub struct SynthesizeRequest {
    pub text: String,
    pub voice: Option<String>,      // Override default
    pub stream: bool,               // Stream chunks vs full buffer
}

#[derive(Serialize)]
pub struct SynthesizeResponse {
    pub audio: AudioBuffer,
    pub voice_used: String,
    pub latency_ms: u64,
}

#[tauri::command]
async fn voice_synthesize(request: SynthesizeRequest) -> Result<SynthesizeResponse, String>;

#[tauri::command]
async fn voice_play(audio: AudioBuffer) -> Result<(), String>;

#[tauri::command]
async fn voice_stop() -> Result<(), String>;

#[tauri::command]
async fn voice_get_devices() -> Result<Vec<AudioDevice>, String>;

#[tauri::command]
async fn voice_set_config(config: VoiceConfig) -> Result<(), String>;

#[tauri::command]
async fn voice_get_config() -> Result<VoiceConfig, String>;
```

### Frontend Voice Module (`web/voice.js`)

```typescript
interface VoiceController {
    /** Synthesize text to speech, returns when audio ready */
    synthesize(text: string, voice?: string): Promise<AudioBuffer>;
    
    /** Play audio buffer, returns when playback completes */
    play(audio: AudioBuffer): Promise<void>;
    
    /** Stop current playback */
    stop(): void;
    
    /** Pause/resume */
    pause(): void;
    resume(): void;
    
    /** Set volume (0-1) */
    setVolume(volume: number): void;
    
    /** Get available audio output devices */
    getDevices(): Promise<AudioDevice[]>;
    
    /** Set output device */
    setDevice(deviceId: string): void;
    
    /** Event: playback progress (0-1) */
    onProgress: (progress: number) => void;
    
    /** Event: playback ended */
    onEnd: () => void;
    
    /** Event: error */
    onError: (error: string) => void;
}

declare function createVoiceController(): VoiceController;
```

---

## 4. Web Search MCP Contract

### Rust MCP Client (`src-tauri/src/mcp/client.rs`)

```rust
#[derive(Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub domain: String,
    pub snippet: String,
    pub rank: u32,
    pub source_engine: String,
}

#[derive(Deserialize)]
pub struct EngineStatus {
    pub backend: String,
    pub google: String,      // "available" | "blocked"
    pub duckduckgo: String,
    pub bing: String,
}

#[derive(Deserialize)]
pub struct PageContent {
    pub url: String,
    pub title: String,
    pub content: String,
    pub length: usize,
}

pub struct McpClient {
    child: tokio::process::Child,
    request_id: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
}

impl McpClient {
    pub async fn spawn() -> Result<Self, McpError>;
    
    /// Search web with automatic engine fallback
    pub async fn search_web(&self, query: &str, max_results: u32) -> Result<Vec<SearchResult>, McpError>;
    
    /// Fetch full page content for citations
    pub async fn get_page_content(&self, url: &str, max_length: usize) -> Result<PageContent, McpError>;
    
    /// Get current engine status
    pub async fn get_engine_status(&self) -> Result<EngineStatus, McpError>;
    
    /// Reset blocked engines
    pub async fn reset_engines(&self) -> Result<(), McpError>;
    
    pub async fn shutdown(&mut self) -> Result<()>;
}
```

### Tauri Commands (`src-tauri/src/mcp/commands.rs`)

```rust
#[tauri::command]
async fn search_web(query: String, max_results: Option<u32>) -> Result<Vec<SearchResult>, String>;

#[tauri::command]
async fn get_webpage_content(url: String, max_length: Option<usize>) -> Result<PageContent, String>;

#[tauri::command]
async fn get_search_engine_status() -> Result<EngineStatus, String>;

#[tauri::command]
async fn reset_search_engines() -> Result<String, String>;
```

### Frontend Search Module (`web/search.js`)

```typescript
interface SearchController {
    search(query: string, maxResults?: number): Promise<SearchResult[]>;
    getPageContent(url: string, maxLength?: number): Promise<PageContent>;
    getEngineStatus(): Promise<EngineStatus>;
    resetEngines(): Promise<void>;
}

declare function createSearchController(): SearchController;
```

---

## 5. Event Flow Specifications

### Message Flow: User Sends Message

```mermaid
sequenceDiagram
    participant User
    participant Frontend as web/app.js
    participant State as AppStateManager
    participant Ambient as web/ambient/
    participant Backend as Tauri
    participant MCP as web-search-mcp
    participant Voice as web/voice.js
    
    User->>Frontend: Submit message
    Frontend->>State: transition(Receiving)
    State->>Ambient: setState(Receiving)
    Frontend->>Backend: invoke(chat_reply)
    
    alt Web search needed
        Backend->>MCP: search_web(query)
        MCP-->>Backend: SearchResult[]
        Backend->>Frontend: inject search results
        State->>Ambient: setState(Searching)
    end
    
    State->>Ambient: setState(Thinking)
    
    Backend-->>Frontend: Stream tokens (SSE)
    State->>Ambient: setState(Generating)
    
    alt Voice enabled + auto_play
        Frontend->>Voice: synthesize(response)
        Voice-->>Frontend: AudioBuffer
        Frontend->>Voice: play(audio)
        Voice->>Ambient: setAudioAmplitude(rms) [loop]
        State->>Ambient: setState(Speaking)
    end
    
    State->>Ambient: setState(Completed)
    State->>Ambient: setState(Idle)
```

### Event Definitions

```typescript
// CustomEvent types dispatched on window

interface AppStateEventDetail {
    from: AppState;
    to: AppState;
    timestamp: number;
}

// Dispatched as: window.dispatchEvent(new CustomEvent('app:state', { detail }))
window.addEventListener('app:state', (e: CustomEvent<AppStateEventDetail>) => { ... });

// Ambient-specific events (internal)
interface AmbientEventDetail {
    state: AppState;
    audioAmplitude?: number;
}

// Voice events
interface VoiceEventDetail {
    type: 'start' | 'progress' | 'end' | 'error';
    progress?: number;  // 0-1
    error?: string;
}

// Search events
interface SearchEventDetail {
    type: 'start' | 'results' | 'error';
    query?: string;
    results?: SearchResult[];
    engine?: string;
    error?: string;
}
```

---

## 6. Settings Schema

### Rust (`src-tauri/src/store.rs`)

```rust
#[derive(Serialize, Deserialize, Default)]
pub struct AmbientConfig {
    pub enabled: bool,
    pub intensity: Intensity,        // Subtle | Normal | Expressive
    pub reduced_motion: bool,        // Respects system setting
}

#[derive(Serialize, Deserialize, Default)]
pub struct VoiceConfig {
    pub enabled: bool,
    pub default_voice: String,       // "builtin" | "JerryV2" | catalog name
    pub auto_play: bool,
    pub volume: f32,                 // 0.0 - 1.0
    pub audio_device: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
pub struct SearchConfig {
    pub enabled: bool,
    pub max_results: u32,
    pub rate_limit_rpm: u32,         // Requests per minute
    pub mcp_server_command: Option<String>,  // Override for power users
}

#[derive(Serialize, Deserialize, Default)]
pub struct WelcomeConfig {
    pub enabled: bool,
    pub completed_version: u32,      // For tour updates
    pub personality: Personality,    // Formal | Warm | Concise
}

#[derive(Serialize, Deserialize, Default)]
pub struct AppConfig {
    pub ambient: AmbientConfig,
    pub voice: VoiceConfig,
    pub search: SearchConfig,
    pub welcome: WelcomeConfig,
    // ... existing fields
}
```

### Frontend Settings UI Contract

```typescript
// Settings panels expose these controls:
// General → Ambient Animation
//   - Toggle: enabled
//   - Select: intensity (Subtle | Normal | Expressive)
//   - Notice: "Reduced motion follows system setting"

// General → Voice
//   - Toggle: enabled
//   - Select: default_voice (builtin | JerryV2 | catalog voices)
//   - Toggle: auto_play
//   - Slider: volume (0-100%)
//   - Select: audio_device (populated from AudioContext)

// General → Web Search
//   - Toggle: enabled
//   - Status: MCP server (Connected/Disconnected/Error)
//   - Number: max_results (1-100)
//   - Number: rate_limit_rpm (1-60)

// General → Welcome Experience
//   - Toggle: enabled
//   - Button: "Replay Welcome Tour"
//   - Select: personality (Formal | Warm | Concise)
```

---

## 7. Audio Playback Contract

### Frontend (`web/voice.js`)

```typescript
interface AudioPlayback {
    // Initialize with audio context
    init(): Promise<void>;
    
    // Play audio buffer, returns promise that resolves on completion
    play(buffer: AudioBuffer): Promise<void>;
    
    // Control
    pause(): void;
    resume(): void;
    stop(): void;
    seek(position: number): void;  // seconds
    
    // Volume
    setVolume(volume: number): void;  // 0-1
    getVolume(): number;
    
    // Device
    setOutputDevice(deviceId: string): Promise<void>;
    getAvailableDevices(): Promise<MediaDeviceInfo[]>;
    
    // Events
    onProgress: (currentTime: number, duration: number) => void;
    onEnd: () => void;
    onError: (error: Error) => void;
    
    // Cleanup
    destroy(): void;
}
```

### Audio Buffer Format

```typescript
interface AudioBuffer {
    samples: Float32Array;    // Interleaved channels (L, R, L, R...)
    sampleRate: number;       // 24000 (Phonon output rate)
    channels: number;         // 1 (mono) or 2 (stereo)
    duration: number;         // seconds
}
```

---

## 8. Configuration Persistence

### File Locations

| Config | Path |
|--------|------|
| Main config | `~/.local/share/com.jerryai.jerry/config.json` |
| Voice assets | `~/.local/share/com.jerryai.jerry/voice/` |
| Search cache | `~/.local/share/com.jerryai.jerry/search/` |
| Welcome state | In main config |

### Migration Strategy

```rust
impl Config {
    pub fn migrate(&mut self) {
        let version = self.version.unwrap_or(0);
        if version < 7 {
            // Add new Stage 7+ configs with defaults
            self.ambient = AmbientConfig::default();
            self.voice = VoiceConfig::default();
            self.search = SearchConfig::default();
            self.welcome = WelcomeConfig::default();
            self.version = Some(7);
        }
    }
}
```

---

## 9. Error Handling Contracts

### Standardized Error Types

```rust
#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error("Model not found: {0}")]
    ModelNotFound(String),
    #[error("Voice not found: {0}")]
    VoiceNotFound(String),
    #[error("Synthesis failed: {0}")]
    SynthesisFailed(String),
    #[error("Audio device error: {0}")]
    AudioDeviceError(String),
    #[error("Model loading failed: {0}")]
    ModelLoadFailed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("All search engines blocked")]
    AllEnginesBlocked,
    #[error("MCP server not running")]
    ServerNotRunning,
    #[error("MCP communication error: {0}")]
    CommunicationError(String),
    #[error("Request timeout")]
    Timeout,
    #[error("Invalid response: {0}")]
    InvalidResponse(String),
}

#[derive(Debug, thiserror::Error)]
pub enum AmbientError {
    #[error("Canvas not supported")]
    CanvasNotSupported,
    #[error("WebGL not available: {0}")]
    WebGlUnavailable(String),
}
```

### Frontend Error Display

```javascript
// All errors → plain-language toast
function handleError(error, context) {
    const message = typeof error === 'string' ? error : error.message;
    toast(`${context}: ${message}`);
    console.error(`[${context}]`, error);
}

// Never expose stack traces or internal errors to user
```

---

## 10. Testing Contracts

### Unit Test Requirements

| Module | Rust Tests | Frontend Tests |
|--------|------------|----------------|
| Voice | `voice_synthesize`, `voice_play`, config round-trip | `synthesize()`, `play()`, `stop()`, device selection |
| Search | `search_web`, `get_page_content`, engine fallback | `search()`, `getPageContent()`, engine status |
| Ambient | N/A (pure frontend) | State transitions, reduced motion, audio reactivity |
| Settings | Config migration, validation | Toggle persistence, apply immediately |

### Integration Test Scenarios

1. **Full conversation with search + voice**
   - Send message → search → generate → speak → stop → replay

2. **Rapid cancel/stop**
   - Send → stop during generation → send again → verify no stale state

3. **Voice disabled → search → generate**
   - Complete flow without voice synthesis

4. **Search engine failure**
   - Block Google → verify DuckDuckGo fallback

5. **Audio device change**
   - Switch output device mid-playback

6. **Reduced motion**
   - System setting → verify static ambient frame

---

## 11. Version Compatibility Matrix

| Component | Version | Compatible With |
|-----------|---------|-----------------|
| `ptts` crate | 0.10.x | `xn` 0.2.x, `candle` 0.7.x |
| Phonon model | `gradium/phonon-31m-en` | `embeddings_ext: ["ba7a5a45@300"]` |
| `web-search-mcp` | Latest main | Python 3.10+, Selenium 4.x |
| `safetensors` | 0.7+ | Voice file format |
| `tokenizers` | 0.23+ | SentencePiece tokenizer |
| `kaudio` | 0.3+ | CPAL audio backend |

---

## 12. Appendix: Complete Event Catalog

| Event Name | Payload | Dispatched By | Consumed By |
|------------|---------|---------------|-------------|
| `app:state` | `{from, to, timestamp}` | `AppStateManager` | Ambient, Stats, Composer |
| `ambient:state` | `{state, audioAmplitude?}` | `AppStateManager` | `ambient.js` |
| `voice:progress` | `{progress}` | `voice.js` | Composer UI |
| `voice:end` | `{}` | `voice.js` | `AppStateManager` |
| `voice:error` | `{error}` | `voice.js` | Toast, `AppStateManager` |
| `search:start` | `{query}` | `search.js` | `AppStateManager`, Ambient |
| `search:results` | `{results, engine}` | `search.js` | Conversation UI |
| `search:error` | `{error}` | `search.js` | Toast, `AppStateManager` |
| `search:status` | `{backend, engines}` | `search.js` | Settings UI |
| `welcome:start` | `{}` | `welcome.js` | Ambient, AppStateManager |
| `welcome:step` | `{step, total}` | `welcome.js` | Tour UI |
| `welcome:end` | `{completed}` | `welcome.js` | `AppStateManager` |
| `settings:changed` | `{section, key, value}` | Settings UI | All modules |

---

## 13. Security Boundaries

| Boundary | Rule |
|----------|------|
| MCP Server | Separate process, stdio only, no network access except search |
| Voice Synthesis | Local only, no network, model files validated |
| Search Results | Treat as untrusted — escape before render |
| Audio Playback | Local device only, no recording |
| Settings | Encrypted at rest (existing Triple Weave) |
| Model Files | Validated GGUF header before load |

---

## 14. Version History

| Version | Date | Changes |
|---------|------|---------|
| 1.0 | 2026-12-21 | Initial contracts for Stages 7-15 |

---

*This document is the authoritative source for all interface contracts. Implementation must conform exactly. Changes require updating this document and all dependent code.*