# Jerry AI Desktop - Backend Architecture Plan

> **Status (Dec 2026):** historical plan — trust `AGENTS.md` and the code over this file. Since it
> was written: inference v1 landed (`src-tauri/src/inference.rs` — llama-server over HTTP/SSE
> through a Tauri `Channel`, not stdout/events), storage is encrypted JSON in the app data dir
> (no SQLite), and the model catalog is 4 models (below). Sections 4–6 describe the original
> design only.

## 1. Overview
Jerry is designed to be a privacy-first, local-only AI chat client. It avoids cloud APIs and instead manages local inference via spawned CLI processes. The backend architecture focuses on simplicity, reliability, and a minimal resource footprint.

## 2. Technology Stack
- **Core Runtime:** Rust (Tauri v2)
- **Inference Engine:** Local CLI binaries (e.g., `llama.cpp` or similar lightweight GGUF runners)
- **Inter-Process Communication (IPC):** Tauri Commands (Rust $\leftrightarrow$ Frontend)
- **Streaming Protocol:** Stdout/Stderr $\rightarrow$ Rust $\rightarrow$ Tauri Events $\rightarrow$ Frontend (JavaScript)
- **Storage:** 
  - **Models:** User's home directory (e.g., `~/.jerry/models/`) to ensure large files are kept outside the application binary.
  - **Chat History & Settings:** SQLite or JSON files in the OS-standard application data directory (e.g., `AppData/Roaming/jerry` on Windows or `~/Library/Application Support/jerry` on macOS).

## 3. Core Components

### A. Process Manager (Rust)
- **Responsibility:** Lifecycle management of model CLI processes.
- **Functionality:**
  - Spawns and monitors child processes.
  - Captures stdout for real-time text streaming.
  - Captures stderr for error reporting.
  - Ensures processes are killed gracefully when the app closes or the user stops a generation.
  - Manages model-specific CLI flags (e.g., temperature, top-p, context window) without exposing them to the user.

### B. Model Manager (Rust)
- **Responsibility:** Handling the "closed catalog" of 4 models.
- **Functionality:**
  - On first run, Jerry asks the user to point it at their own GGUF model files (LFM3-VL-2B Q4_K_M is required; Gemma, Lunaris and Ministral are optional and can be skipped).
  - Validates each picked file (`.gguf` extension + `GGUF` magic header) before saving the path.
  - Maps model keys (`lfm3vl`, `ministral`, `gemma`, `lunaris`) to local file paths stored in the encrypted-settings config.
  - The `llama-server` engine binary itself is auto-downloaded from official llama.cpp GitHub releases (CPU builds; Metal on macOS) and extracted into the app data folder on first launch.

### C. Conversation Engine (Rust)
- **Responsibility:** Managing the state of chat sessions.
- **Functionality:**
  - Persists message history (User messages + AI responses).
  - Formats prompts for the CLI (e.g., applying ChatML or Llama-3 templates before sending to the process).
  - Handles context window management (trimming/summarizing older messages to fit model limits).

## 4. Data Flow (Inference Example)
1. **Trigger:** User sends a message in the UI.
2. **Command:** Frontend calls `invoke('start_chat', { modelKey: 'gemma', prompt: 'Hello!' })`.
3. **Spawn:** Rust spawns the `llama.cpp` process with the correct model path and parameters.
4. **Stream:** 
   - As the CLI writes to `stdout`, Rust reads the line.
   - Rust emits a Tauri event: `window.emit('chat-delta', { text: ' Hello!' })`.
5. **UI Update:** The frontend listens for `chat-delta` and appends the incoming text to the current message bubble in real-time.
6. **Completion:** When `stdout` reaches EOF, Rust emits `chat-done` and cleans up the process.

## 5. Error Handling Strategy
- **User-Friendly Errors:** Instead of showing `Error: Process exited with code 1 (exit status 1)`, the backend translates known CLI failures into plain-language messages like *"The model failed to load. Please check if you have enough memory."*
- **Process Hangs:** A watchdog timer in Rust will kill any process that remains in a "running" state for an abnormally long time without output.
- **Disk Space:** Check available space before initiating model downloads.

## 6. Implementation Phases
1. **Phase 1 (Foundation):** Tauri project scaffolding and basic IPC command setup.
2. **Phase 2 (Process):** Implement the `Process Manager` that can spawn a dummy CLI and stream text.
3. **Phase 3 (Model Management):** Implement model downloading and path management.
4. **Phase 4 (Integration):** Full loop: Download $\rightarrow$ Load $\rightarrow$ Chat $\rightarrow$ Save.
