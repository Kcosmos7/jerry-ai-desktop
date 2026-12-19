# Jerry AI Desktop: Project End Goal

## Mission & Vision
Jerry is a premium, local-first AI chat client designed specifically for **non-computer-savvy users**. The goal is to provide a seamless, "magical" AI experience that requires zero technical configuration, no accounts, and no cloud dependencies.

**Core Philosophy:**
- **Privacy First:** No telemetry, no cloud APIs, no accounts. Everything stays on the user's machine.
- **Zero Friction:** No developer jargon. One-tap chat. Simple, beautiful interface.
- **Local Power:** Leveraging the user's hardware through efficient local model execution.

---

## Technical Architecture

### 1. Frontend (The "Claude-Inspired" Interface)
- **Design Language:** Minimalistic, high-quality typography, smooth animations (using CSS transitions/springs), and a "paper" feel.
- **Framework:** Static HTML + CSS + vanilla JS in `web/` (no bundler), rendered by Tauri's native webview. A built-in mock backend lets the UI run in a plain browser for preview/testing.
- **Key Components:**
  - **Sidebar:** Manages conversation history with a "Recent" section and a "New Chat" action.
  - **Splash Screen:** "No conversations yet" state with a clear "New chat" entry point.
  - **Model Selection Chip:** An animated, intuitive dropdown chip that allows quick switching between core models.
  - **Chat Interface:** A clean, focused conversation area with a distraction-free composer.
  - **Status Indicators:** Visual cues (like a pulsing dot) to reassure the user that the app is running locally.
  - **Unlock Screen:** A minimal startup passcode gate — one field, one button, plain language ("Unlock Jerry"). No jargon like "key" or "decryption".

### 2. Backend (Tauri & Rust)
- **Runtime:** Tauri v2 (Rust-based desktop wrapper).
- **Process Management:** Instead of relying on REST APIs (like Ollama), the backend directly spawns and manages model CLI processes.
- **Streaming Architecture:** Real-time streaming of model `stdout` from the CLI processes directly into the frontend UI for a responsive, "typing" effect.
- **Model Management:** 
  - Users supply their own GGUF model files. On first run, Jerry asks them to point to a file (opens a native file picker) and validates the `GGUF` header before saving the path.
  - Ministral 3 3B (reasoning) is the required first-screen model; Gemma and Lunaris are offered on separate screens and can be skipped.
  - Each model screen offers a "Don't have it downloaded? Download it here!" action (link to be supplied).
  - The `llama-server` engine binary is downloaded automatically from official llama.cpp GitHub releases (CPU builds, Metal on macOS) into the app data folder.
  - Automated lifecycle management (starting/stopping processes).

### 3. At-Rest Conversation Encryption ("Triple Weave")
All conversation data is encrypted at rest on disk using a proprietary scheme called **Triple Weave**. It is entirely undocumented — no public spec, no format markers, no magic headers exist anywhere. Only Jerry's compiled code knows how to reverse it.

**Startup Passcode Gate:**
- On startup, Jerry shows the unlock screen and asks for the passcode.
- The decryption key is **derived from the password in real time**. It lives only in memory — never written to disk, ever. There is no stored key to steal; a thief who copies the files has nothing but ciphertext.
- **Correct passcode** → conversations decrypt into clean history and the app unlocks.
- **Wrong passcode** → every conversation decrypts as undecodable garbage (the data itself gives zero hints).

**The Triple Weave scheme — three stacked layers, each keyed from a different slice of the password-derived key:**
1. **Keystream Chain:** A rolling XOR keystream seeded by the derived key + conversation ID, so every conversation uses a unique stream even under the same passcode.
2. **Substitution Weave:** Full-alphabet byte substitution through an S-box generated at runtime from a second slice of the key. No tables stored anywhere — it's regenerated fresh on every launch.
3. **Sliding Shift:** A position-based cascade where each byte is shifted by its index × a secret constant, defeating pattern and frequency analysis so adjacent messages look completely unrelated.

**Why a hacker struggles / why Jerry doesn't:**
- Reversing the data requires knowing all three proprietary layers *and* their exact order — none of which appear in any documentation or file format.
- Every layer depends on the passcode-derived key, so "cracking" it means guessing the passcode itself, not recovering a stored secret.
- Each conversation embeds an encrypted sentinel: if it doesn't decrypt to the expected value, Jerry knows the passcode was wrong and simply keeps you at the unlock screen (the files remain pure garbage to anyone else).

> *Honest note:* Triple Weave is lightweight, obfuscation-grade protection — strong enough that stolen or snooped conversation files are worthless junk. Its strongest property is structural: **no key ever touches disk.**

---

## Model Catalog
The application features a curated, hardcoded selection of three specific models to prevent user overwhelm:

| Model Name | Purpose | Personality/Vibe | Setup |
| :--- | :--- | :--- | :--- |
| **Gemma 12B QAT Q4** | General Purpose | The default assistant for everyday tasks. | Optional (skippable) |
| **Ministral 3 3B** | Reasoning | Focused on step-by-step logic and problem-solving. | Required first screen |
| **Lunaris 8B** | Creative/Uncensored | For storytelling, creative writing, and freeform exploration. | Optional (skippable) |

Setup screens ask the user to point Jerry at their own `.gguf` files. Download-link buttons are present on each screen, with URLs still to be supplied. Any model skipped during setup can be added later from the model menu, which marks unconfigured models and opens the same file picker.

---

## UX/UI Requirements (The Quality Bar)
- **No Jargon:** Replace "Inference," "Weights," or "CLI" with "Thinking," "Brain," or "Model."
- **Error Handling:** Plain-language errors. If a model fails to load, tell the user what's happening in human terms.
- **Performance:** Fast startup and responsive UI.
- **Accessibility:** High contrast where needed, but maintaining a "soft" aesthetic.

---

## Implementation Roadmap

### Phase 1: Foundation (Complete)
- [x] Frontend UI scaffolding (HTML/CSS/JS) — no bundler, static `web/` folder.
- [x] Model selection chip, animations, and popover.
- [x] Sidebar, conversation history, and empty/splash states.
- [x] Tauri v2 project scaffold (`src-tauri/`, capabilities, icons).

### Phase 2: Core Backend (Complete)
- [x] Passcode gate: create passcode on first run, unlock on later launches.
- [x] **Triple Weave** encryption implemented in Rust (keystream chain + S-box + sliding shift), key derived from passcode via PBKDF2 and held in memory only.
- [x] Encrypted conversation persistence (JSON files with per-conversation ciphertext + sentinel).
- [x] First-run model wizard: point to GGUF files, validate header, Ministral required, Gemma/Lunaris optional.
- [x] `llama-server` auto-download from official llama.cpp GitHub releases (CPU builds; Metal on macOS), with safe extraction.
- [x] Developer mode panel (Ctrl+Shift+Alt+D) with live diagnostics.

### Phase 3: Inference & Polish (Next)
- [ ] Spawn `llama-server` with the selected model and stream output into the chat UI (user is wiring the runner).
- [ ] Prompt formatting and context-window management per model.
- [ ] Finalize error handling for all edge cases (download failures, disk space, missing files).
- [ ] Performance optimization and asset bundling.
- [ ] Final UI polish (transitions, shadows, themes).
