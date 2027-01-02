/* Jerry AI Desktop — frontend behaviour.
 *
 * Talks to the Rust backend through Tauri's invoke() when running inside the
 * desktop app. When opened in a plain browser (for UI preview/testing) it
 * falls back to an in-memory mock so the whole flow can be exercised.
 */
(() => {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const hasTauri = typeof window.__TAURI__ !== "undefined" && window.__TAURI__.core;

  const invoke = async (command, args) => {
    if (hasTauri) return window.__TAURI__.core.invoke(command, args);
    return Mock.invoke(command, args);
  };

  /* ============================================================
     Theme — light / dark / system (Soft Spectrum, Screen I).
     The stored preference lives in localStorage ("jerry.theme");
     index.html applies it before first paint to avoid a flash,
     and this module keeps it in sync afterwards. data-theme must
     sit on <html> so tokens.css resolves correctly.
     ============================================================ */
  const THEME_KEY = "jerry.theme";
  const themeQuery = window.matchMedia("(prefers-color-scheme: dark)");

  const storedTheme = () => {
    try {
      const value = localStorage.getItem(THEME_KEY);
      return value === "light" || value === "dark" ? value : "system";
    } catch {
      return "system";
    }
  };

  const resolveTheme = (mode) =>
    mode === "light" || mode === "dark"
      ? mode
      : themeQuery.matches ? "dark" : "light";

  const applyTheme = (mode) => {
    document.documentElement.dataset.theme = resolveTheme(mode);
  };

  // Follow the OS while the preference is "system".
  const syncHljsTheme = () => {
    const link = document.getElementById("hljsTheme");
    if (link) {
      link.href =
        resolveTheme(storedTheme()) === "dark"
          ? "vendor/highlight-github-dark.css"
          : "vendor/highlight-github.css";
    }
  };

  themeQuery.addEventListener("change", () => {
    if (storedTheme() === "system") {
      applyTheme("system");
      syncHljsTheme();
    }
  });

  // Exposed for the settings screens (and Playwright checks).
  window.JerryTheme = {
    get: storedTheme,
    set(mode) {
      const value = mode === "light" || mode === "dark" ? mode : "system";
      try {
        localStorage.setItem(THEME_KEY, value);
      } catch {
        /* preview-only storage; ignore failures */
      }
      applyTheme(value);
      syncHljsTheme();
      return value;
    },
  };

  /* ============================================================
     Soft Spectrum (designsystem.md §4) — the signature animation.
     spectrum.js owns the layers and the performance contract
     (visibility/off-screen pause, reduced-motion fallback); this
     section only attaches the three permitted hosts and drives
     their state from real app events. Presentation only — no
     invoke calls here.
     ============================================================ */
  const spectrum = { composer: null, welcome: null, gate: null };
  let composerSpectrumTimer = null;
  let gateSpectrumTimer = null;

  function attachSpectrum() {
    if (!window.JerrySpectrum) return;
    const attach = (el) => {
      if (!el) return null;
      try {
        return window.JerrySpectrum.attach(el);
      } catch (error) {
        console.error("spectrum attach failed", error);
        return null;
      }
    };
    // Composer rim + welcome backdrop + unlock card (§4 placement:
    // never behind messages, never across the whole application).
    spectrum.composer = attach(document.querySelector(".composer-host"));
    spectrum.welcome = attach($("emptyState"));
    spectrum.gate = attach(document.querySelector(".gate-card"));
    // Jerry's portrait: designsystem §4 asks for the flowing
    // spectrum "behind or around the welcome area", and the tour is the
    // first thing a new user sees.
    spectrum.butler = attach(document.querySelector(".welcome-avatar"));
  }

  // The composer follows the reply lifecycle: thinking before the
  // first token, generating while tokens stream, then a completed
  // or error moment that eases back to idle so the next send starts
  // from the ambient baseline.
  function setComposerSpectrum(state) {
    if (composerSpectrumTimer) {
      clearTimeout(composerSpectrumTimer);
      composerSpectrumTimer = null;
    }
    if (!spectrum.composer) return;
    spectrum.composer.setState(state);
    
    // Dispatch ambient state event
    const ambientStateMap = {
      thinking: 'thinking',
      generating: 'generating',
      completed: 'completed',
      error: 'error',
      idle: 'idle'
    };
    const ambientState = ambientStateMap[state];
    if (ambientState) {
      window.dispatchEvent(new CustomEvent('app:state', { 
        detail: { state: ambientState } 
      }));
    }
    
    if (state === "completed" || state === "error") {
      composerSpectrumTimer = setTimeout(() => {
        composerSpectrumTimer = null;
        if (spectrum.composer) spectrum.composer.setState("idle");
      }, state === "completed" ? 2000 : 2400);
    }
  }

  // The unlock card washes briefly on a failed passcode (the text
  // carries the message; the wash is atmosphere). clearGateError()
  // returns it to idle as the next attempt starts, which is also
  // what lets a later failure re-trigger the one-shot wash.
  function setGateSpectrumError() {
    if (gateSpectrumTimer) {
      clearTimeout(gateSpectrumTimer);
      gateSpectrumTimer = null;
    }
    if (!spectrum.gate) return;
    spectrum.gate.setState("error");
    gateSpectrumTimer = setTimeout(() => {
      gateSpectrumTimer = null;
      if (spectrum.gate) spectrum.gate.setState("idle");
    }, 2400);
  }

  function resetGateSpectrum() {
    if (gateSpectrumTimer) {
      clearTimeout(gateSpectrumTimer);
      gateSpectrumTimer = null;
    }
    if (spectrum.gate) spectrum.gate.setState("idle");
  }

  /* ============================================================
     Markdown — on-device rendering of assistant replies with the
     vendored marked + highlight.js (web/vendor/, pinned). Model
     output is untrusted text, so: raw HTML tokens become visible
     text (never markup), link schemes are allowlisted (marked 15
     does not block javascript: itself — verified), and images are
     never fetched (offline-first) — their alt text is shown.
     ============================================================ */
  const escapeHtml = (text) =>
    String(text)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");

  const ALLOWED_LINK_SCHEMES = ["http", "https", "mailto"];

  if (window.marked) {
    window.marked.use({
      renderer: {
        html({ text }) {
          return escapeHtml(text);
        },
        link({ href, title, text, tokens, autolink }) {
          const parsed = autolink ? escapeHtml(text) : this.parser.parseInline(tokens);
          const scheme = /^\s*([a-z][a-z0-9+.-]*):/i.exec(href || "");
          if (!scheme || !ALLOWED_LINK_SCHEMES.includes(scheme[1].toLowerCase())) {
            return parsed; // keep the readable text, drop the anchor
          }
          let out = '<a href="' + escapeHtml(href) + '"';
          if (title) out += ' title="' + escapeHtml(title) + '"';
          return out + ' target="_blank" rel="noopener noreferrer">' + parsed + "</a>";
        },
        image({ text }) {
          // No runtime image fetches from model output: show alt text.
          return text ? "<em>" + escapeHtml(text) + "</em>" : "";
        },
      },
    });
  }

  // Saved replies never change, so their rendered HTML is cached by
  // content; streaming renders bypass the cache (their key would churn).
  const mdCache = new Map();

  function renderMarkdown(text, { cache = false } = {}) {
    if (!window.marked) return escapeHtml(text || "");
    const source = text || "";
    if (cache) {
      const hit = mdCache.get(source);
      if (hit !== undefined) return hit;
    }
    const html = window.marked.parse(source);
    if (cache) mdCache.set(source, html);
    return html;
  }

  function highlightCode(root) {
    if (!window.hljs) return;
    for (const block of root.querySelectorAll("pre code")) {
      try {
        window.hljs.highlightElement(block);
      } catch {
        /* an unknown language must never break rendering */
      }
    }
  }

  /* Where each file lives and how big it is — every URL and byte count was
   * verified live against the host before it went in. Keys match the
   * backend's download keys; `gemma_mtp` is Gemma's optional speed-up extra. */
  const MODEL_DOWNLOADS = {
    lfm3vl: {
      url: "https://huggingface.co/lmstudio-community/LFM3-VL-2B-GGUF/resolve/main/LFM3-VL-2B-Q4_K_M.gguf?download=true",
      bytes: 1099627104,
    },
    gemma: {
      url: "https://huggingface.co/HauhauCS/Gemma4-12B-QAT-Uncensored-HauhauCS-Balanced/resolve/main/Gemma4-12B-QAT-Uncensored-HauhauCS-Balanced-Q4_K_M.gguf",
      bytes: 7381381760,
    },
    lunaris: {
      url: "https://huggingface.co/mradermacher/L3-8B-Lunaris-v1-heretic-GGUF/resolve/main/L3-8B-Lunaris-v1-heretic.Q5_K_S.gguf",
      bytes: 5599294816,
    },
    ministral: {
      url: "https://huggingface.co/mistralai/Ministral-3-3B-Instruct-2512-GGUF/resolve/main/Ministral-3-3B-Instruct-2512-Q5_K_M.gguf",
      bytes: 2474178720,
    },
    gemma_mtp: {
      url: "https://huggingface.co/HauhauCS/Gemma4-12B-QAT-Uncensored-HauhauCS-Balanced/resolve/main/mtp-gemma-4-12B-it.gguf",
      bytes: 253707328,
    },
  };

  // Only LFM3-VL appears in the first-run wizard (flagged `wizard`); every
  // other model is added later from the model menu.
  const MODELS = [
    {
      key: "lfm3vl",
      label: "LFM3-VL 2B Q4",
      dot: "var(--dot-lfm3)",
      desc: "Fast reasoning & step-by-step thinking",
      required: true,
      wizard: true,
      stepTitle: "Set up your first model",
      stepSub:
        "Jerry needs a model file to think with. Start with LFM3-VL 2B — the fast reasoning model.",
    },
    {
      key: "gemma",
      label: "Gemma 12B QAT Q4",
      dot: "var(--dot-gemma)",
      desc: "General purpose assistant",
    },
    {
      key: "lunaris",
      label: "Lunaris 8B",
      dot: "var(--dot-lunaris)",
      desc: "Uncensored & creative",
    },
    {
      key: "ministral",
      label: "Ministral 3 3B",
      dot: "var(--dot-ministral)",
      desc: "Reasoning & step-by-step",
    },
  ];

  const WIZARD = MODELS.filter((model) => model.wizard);

  // ============================================================
  // Stage 12: Unified App State Machine
  // Single source of truth for: ambient, UI indicators, stats
  // sidebar, composer state, voice playback, search, generation.
  // Transitions only via explicit setAppState() — no implicit.
  // ============================================================
  const AppState = {
    IDLE: "idle",
    RECEIVING: "receiving",
    THINKING: "thinking",
    SEARCHING: "searching",
    GENERATING: "generating",
    SPEAKING: "speaking",
    COMPLETED: "completed",
    ERROR: "error",
  };

  // Valid transitions: fromState -> Set of allowed toStates
  const VALID_TRANSITIONS = new Map([
    // SPEAKING is reachable straight from a settled state: voice replies
    // auto-play (and the welcome tour speaks) once the app is idle or a
    // reply has finished — there is no generation in flight to be
    // coming from. Without these two edges the SPEAKING state could only
    // ever be entered mid-generation, so every other spoken line was
    // silently refused by this guard.
    [AppState.IDLE, new Set([AppState.RECEIVING, AppState.SPEAKING])],
    [AppState.RECEIVING, new Set([AppState.SEARCHING, AppState.THINKING, AppState.ERROR])],
    [AppState.SEARCHING, new Set([AppState.THINKING, AppState.ERROR])],
    [AppState.THINKING, new Set([AppState.GENERATING, AppState.ERROR])],
    [AppState.GENERATING, new Set([AppState.SPEAKING, AppState.COMPLETED, AppState.ERROR])],
    [AppState.SPEAKING, new Set([AppState.COMPLETED, AppState.ERROR])],
    [AppState.COMPLETED, new Set([AppState.IDLE, AppState.RECEIVING, AppState.SPEAKING])],
    [AppState.ERROR, new Set([AppState.IDLE, AppState.RECEIVING])],
  ]);

  // Voice Agent loop (Stage 16): the agent's four states map onto this
  // machine — Listening is RECEIVING, Thinking is THINKING, Speaking is
  // SPEAKING, Standby is IDLE. The edges added here are the voice loop's
  // own moves:
  //   - a finished reply goes straight back to listening (follow-up, no
  //     wake word needed): SPEAKING → RECEIVING
  //   - silence, an empty reply, an error, or a stop returns to idle:
  //     RECEIVING/THINKING/SPEAKING → IDLE
  //   - a reply's first audio can come straight from thinking — voice
  //     never passes through GENERATING, sentences stream into speech
  //     as the model writes them: THINKING → SPEAKING
  //   - a search happens mid-thought and the spoken answer follows it
  //     directly: THINKING → SEARCHING, SEARCHING → SPEAKING
  VALID_TRANSITIONS.get(AppState.RECEIVING).add(AppState.IDLE);
  VALID_TRANSITIONS.get(AppState.THINKING).add(AppState.SPEAKING);
  VALID_TRANSITIONS.get(AppState.THINKING).add(AppState.SEARCHING);
  VALID_TRANSITIONS.get(AppState.THINKING).add(AppState.IDLE);
  VALID_TRANSITIONS.get(AppState.SPEAKING).add(AppState.RECEIVING);
  VALID_TRANSITIONS.get(AppState.SPEAKING).add(AppState.IDLE);
  VALID_TRANSITIONS.get(AppState.SEARCHING).add(AppState.SPEAKING);

  function canTransition(from, to) {
    const allowed = VALID_TRANSITIONS.get(from);
    return allowed ? allowed.has(to) : false;
  }

  // Guard to prevent concurrent state transitions
  let isTransitioning = false;

  function setAppState(newState, meta = {}) {
    // Prevent re-entrant transitions
    if (isTransitioning) {
      console.warn(`State transition blocked: already transitioning (${app.state} -> ${newState})`);
      return false;
    }

    const oldState = app.state;
    if (oldState === newState) return false; // no-op

    if (!canTransition(oldState, newState)) {
      console.warn(`Invalid state transition: ${oldState} -> ${newState}`);
      return false;
    }

    isTransitioning = true;
    try {
      app.state = newState;
      app.stateMeta = meta;

      // Dispatch for ambient animation
      window.dispatchEvent(new CustomEvent("app:state", {
        detail: { state: newState, meta }
      }));

      // Update UI components that react to global state
      syncUIForState(newState, meta);

      // Stats sidebar phase (must match mock expectations: "reading" for prefill, "writing" for generation)
      if (newState === AppState.RECEIVING || newState === AppState.SEARCHING || newState === AppState.THINKING) {
        stats.phase = "reading";
      } else if (newState === AppState.GENERATING) {
        stats.phase = "writing";
      } else if (newState === AppState.SPEAKING) {
        stats.phase = "speaking";
      } else {
        stats.phase = null;
      }
      refreshStats();

      // Auto-transition: COMPLETED -> IDLE after 2s (unless voice is speaking)
      if (newState === AppState.COMPLETED) {
        clearTimeout(app._idleTimer);
        app._idleTimer = setTimeout(() => {
          if (app.state === AppState.COMPLETED && !app.voiceEnabled) {
            setAppState(AppState.IDLE);
          }
        }, 2000);
      }

      // Auto-transition: SPEAKING -> COMPLETED handled by voice playback onEnd
      // ERROR -> IDLE after 2.4s (matching original setComposerSpectrum behavior)
      if (newState === AppState.ERROR) {
        clearTimeout(app._idleTimer);
        app._idleTimer = setTimeout(() => {
          if (app.state === AppState.ERROR) {
            setAppState(AppState.IDLE);
          }
        }, 2400);
      }

      return true;
    } finally {
      isTransitioning = false;
    }
  }

  // (app.setAppState is assigned right after the app object below, once
  // `const app` exists — assigning it earlier trips the temporal dead zone.)

  // Centralized UI sync — all components that reflect global state
  function syncUIForState(state, meta) {
    // Composer: send/stop button swap
    const isGenerating = state === AppState.GENERATING || state === AppState.SPEAKING;
    const isBusy = state !== AppState.IDLE && state !== AppState.COMPLETED && state !== AppState.ERROR;
    const sendBtn = $("sendBtn");
    const stopBtn = $("stopBtn");
    if (sendBtn) sendBtn.hidden = isGenerating;
    if (stopBtn) stopBtn.hidden = !isGenerating;
    if (stopBtn) stopBtn.disabled = false;

    // Search button visibility
    updateSearchButtonVisibility();

    // Voice button states on latest assistant message
    updateVoiceButtonsForState(state);

    // Ambient: composer spectrum follows global state for generating/speaking/completed/error
    // (searching/thinking/receiving handled by setAppState dispatch)
    if (spectrum.composer) {
      const composerStateMap = {
        [AppState.THINKING]: "thinking",
        [AppState.GENERATING]: "generating",
        [AppState.COMPLETED]: "completed",
        [AppState.ERROR]: "error",
        [AppState.IDLE]: "idle",
      };
      const cs = composerStateMap[state];
      if (cs) spectrum.composer.setState(cs);
    }

    // Gate/welcome spectrum unchanged
  }

  function updateVoiceButtonsForState(state) {
    // Update play/pause/stop buttons on assistant messages
    const messages = document.querySelectorAll(".msg-row.assistant .msg-md");
    messages.forEach((msgEl, idx) => {
      const row = msgEl.closest(".msg-row.assistant");
      if (!row) return;
      const voiceBtn = row.querySelector(".act-btn.voice-btn");
      if (!voiceBtn) return;

      const isLast = idx === messages.length - 1;
      const isPlaying = app.currentVoicePlayback && app.currentVoicePlayback.messageId === voiceBtn.dataset.messageId;

      if (state === AppState.SPEAKING && isLast && isPlaying) {
        voiceBtn.classList.add("playing");
        voiceBtn.title = "Pause";
        voiceBtn.setAttribute("aria-label", "Pause playback");
      } else if (state === AppState.COMPLETED || state === AppState.IDLE) {
        voiceBtn.classList.remove("playing");
        voiceBtn.title = "Play";
        voiceBtn.setAttribute("aria-label", "Play reply");
      }
    });
  }

  // Cancel all in-flight async work (search, synthesis, generation)
  async function cancelAllPending() {
    // Stop generation
    if (app.state === AppState.GENERATING || app.state === AppState.SPEAKING) {
      try { await invoke("stop_generation"); } catch {}
    }
    // Stop voice playback
    stopVoicePlayback();
    // Cancel search (no backend cancel, but we drop local results)
    app.searchResults = null;
    app.searchQuery = null;
    hideSearchPanel();
    // Reset generation flag
    stopRequested = false;
  }

  // Prevent multiple simultaneous sends
  let isSending = false;

  async function sendMessage(event) {
    // Cancel the form's default submit FIRST, synchronously: without it the
    // browser navigates to the same URL, reloading the page — which throws
    // away the typed message and drops the user back on the lock screen.
    // (This regressed when the isSending guard was wrapped around handleSend
    // and stopped forwarding the event.)
    if (event) event.preventDefault();
    if (isSending) return;
    isSending = true;
    try {
      await handleSend(event);
    } finally {
      isSending = false;
    }
  }

  const app = {
    snapshot: null,
    current: null,
    conversations: [],
    selectedModel: localStorage.getItem("jerry.model") || "lfm3vl",
    wizard: { step: 0, models: {} },
    busy: false,
    enginePoll: null,
    pendingDelete: null,
    // Stage 12: unified state
    state: AppState.IDLE,
    stateMeta: {},
    // Web search state
    webSearchEnabled: true,
    searchMax: 8,
    searchPanelSecs: 2,
    searchResults: null,
    searchQuery: null,
    searchPanelOpen: false,
    // Voice playback state
    voiceEnabled: false,
    voiceAutoPlay: false,
    voiceDefaultVoice: "jerryv2",
    voiceVolume: 1.0,
    voiceSink: "",
    audioContext: null,
    voiceCache: new Map(),
    currentVoicePlayback: null,
    // Ambient animation state (Stage 13)
    ambientEnabled: true,
    ambientIntensity: "normal",
    // Mode selector (Stage 16): "chat" | "voice". Persisted in
    // localStorage; boot() reads it back before the gate so the right
    // screen is ready the moment the app unlocks.
    mode: "chat",
  };

  // Attach methods to app object so they're accessible to modules like welcome.js
  // These are defined later in the IIFE but we assign them here for early reference
  app.synthesizeAndPlay = null; // will be assigned after function definition
  app.setAppState = setAppState; // function declaration — hoisted, safe here
  app.saveUserSettings = null; // will be assigned after function definition

  /* ---------------- small helpers ---------------- */

  function toast(message, ms = 3600) {
    const el = $("toast");
    if (!el) return;
    el.textContent = message;
    el.hidden = false;
    clearTimeout(toast._timer);
    toast._timer = setTimeout(() => {
      if (el && !el.hidden) el.hidden = true;
    }, ms);
  }

  // Properly clean up all app resources
  function cleanupApp() {
    // Clear all intervals
    if (app.enginePoll) {
      clearInterval(app.enginePoll);
      app.enginePoll = null;
    }
    if (app._idleTimer) {
      clearTimeout(app._idleTimer);
      app._idleTimer = null;
    }
    if (toast._timer) {
      clearTimeout(toast._timer);
      toast._timer = null;
    }
    // Stop voice playback
    stopVoice();
    // Destroy ambient
    if (app.ambient) {
      app.ambient.destroy();
      app.ambient = null;
    }
    // Close any open panels/menus
    closeMsgMenu();
    hideSearchPanel();
    // Clear pending delete
    app.pendingDelete = null;
    // Clear voice playback
    app.currentVoicePlayback = null;
    // Clear search state
    app.searchResults = null;
    app.searchQuery = null;
    app.searchPanelOpen = false;
  }

  function relativeTime(ts) {
    if (!ts) return "";
    const diff = Date.now() - ts;
    const minute = 60000;
    const hour = 60 * minute;
    const day = 24 * hour;
    if (diff < minute) return "Just now";
    if (diff < hour) return `${Math.floor(diff / minute)}m ago`;
    if (diff < day) return `${Math.floor(diff / hour)}h ago`;
    if (diff < 7 * day) return `${Math.floor(diff / day)}d ago`;
    return new Date(ts).toLocaleDateString();
  }

  function basename(path) {
    if (!path) return "";
    const parts = String(path).split(/[\\/]/);
    return parts[parts.length - 1] || path;
  }

  function setSendReady() {
    const input = $("input");
    const btn = $("sendBtn");
    if (!input || !btn) return;
    const hasText = input.value.trim().length > 0;
    btn.classList.toggle("ready", hasText);
  }

  // While a reply generates, Send swaps to Stop in the same spot
  // (Screen D) — one control, no layout shift.
  let generating = false;
  let stopRequested = false;
  // Expose for mock backend
  window.__JERRY_STOP_REQUESTED = false;
  Object.defineProperty(window, '__JERRY_STOP_REQUESTED', {
    get() { return stopRequested; },
    set(v) { stopRequested = v; }
  });

  function setGenerating(on) {
    generating = on;
    stopRequested = false;
    $("stopBtn").hidden = !on;
    $("sendBtn").hidden = on;
    $("stopBtn").disabled = false;
    setSendReady();
    updateSearchButtonVisibility();
  }

  async function stopGeneration() {
    // Can stop from GENERATING, SPEAKING, or THINKING states
    if (![AppState.GENERATING, AppState.SPEAKING, AppState.THINKING].includes(app.state) || stopRequested) return;
    stopRequested = true;
    const stopBtn = $("stopBtn");
    if (stopBtn) stopBtn.disabled = true;
    // The stream ends at the next chunk; whatever text already arrived
    // stays as the reply. The engine itself keeps running.
    try {
      await invoke("stop_generation");
    } catch {
      /* the reply settles on its own either way */
    } finally {
      // Always reset the stop flag so the next send works
      stopRequested = false;
      const btn = $("stopBtn");
      if (btn) btn.disabled = false;
    }
    // Stop voice playback if speaking
    if (app.state === AppState.SPEAKING) {
      stopVoicePlayback();
    }
  }

  // Debounced autosize to avoid layout thrashing
  const autosizeDebounced = (() => {
    let timeout = null;
    return (textarea) => {
      if (!textarea) return;
      clearTimeout(timeout);
      timeout = setTimeout(() => {
        if (!textarea) return;
        textarea.style.height = "auto";
        textarea.style.height = Math.min(textarea.scrollHeight, 200) + "px";
      }, 0);
    };
  })();

  /* ---------------- voice playback engine ---------------- */

  // Initialize AudioContext (must be triggered by user interaction)
  function ensureAudioContext() {
    if (!app.audioContext) {
      app.audioContext = new (window.AudioContext || window.webkitAudioContext)({ sampleRate: 24000 });
      // A playback device chosen in Settings follows the context it
      // belongs to, so route every freshly created context to it.
      if (app.voiceSink && typeof app.audioContext.setSinkId === "function") {
        app.audioContext.setSinkId(app.voiceSink).catch(() => {
          /* the device is gone — the system default keeps working */
        });
      }
    }
    if (app.audioContext.state === "suspended") {
      app.audioContext.resume();
    }
    return app.audioContext;
  }

  // Decode audio data and play it
  async function playVoice(audioBuffer, options = {}) {
    const { onEnd, onProgress, volume = 1.0 } = options;
    const ctx = ensureAudioContext();

    // Stop any currently playing voice
    stopVoice();

    try {
      // Create proper AudioBuffer from samples (the backend returns raw samples, not encoded audio)
      const buffer = ctx.createBuffer(
        audioBuffer.channels,
        audioBuffer.samples.length / audioBuffer.channels,
        audioBuffer.sample_rate
      );
      for (let ch = 0; ch < audioBuffer.channels; ch++) {
        const channelData = buffer.getChannelData(ch);
        for (let i = 0; i < channelData.length; i++) {
          channelData[i] = audioBuffer.samples[i * audioBuffer.channels + ch];
        }
      }

      const source = ctx.createBufferSource();
      source.buffer = buffer;

      const gainNode = ctx.createGain();
      gainNode.gain.value = Math.max(0, Math.min(1, volume * app.voiceVolume));

      source.connect(gainNode);
      gainNode.connect(ctx.destination);

      const startTime = ctx.currentTime;
      const duration = buffer.duration;
      source.start(0);

      // Progress reporting for ambient animation (~30fps = ~33ms)
      let progressInterval = null;
      if (onProgress) {
        progressInterval = setInterval(() => {
          const elapsed = ctx.currentTime - startTime;
          const progress = Math.min(1, elapsed / duration);
          onProgress(progress, elapsed, duration);
          // Compute RMS for ambient
          if (app.ambient && typeof app.ambient.getRMS === "function") {
            const rms = computeRMS(buffer, ctx.currentTime - startTime, duration);
            if (rms > 0) {
              window.dispatchEvent(new CustomEvent("ambient:audio", { detail: rms }));
            }
          }
        }, 33);
      }

      const playback = {
        source,
        gainNode,
        buffer,
        startTime,
        duration,
        progressInterval,
        onEnd,
      };
      app.currentVoicePlayback = playback;

      // Handle completion
      source.onended = () => {
        if (progressInterval) clearInterval(progressInterval);
        app.currentVoicePlayback = null;
        if (onEnd) onEnd();
        // Return to COMPLETED via state machine
        if (app.state === AppState.SPEAKING) {
          setAppState(AppState.COMPLETED);
        }
      };

      // Transition to SPEAKING via state machine
      if (app.state === AppState.COMPLETED || app.state === AppState.IDLE) {
        setAppState(AppState.SPEAKING);
      }

      return playback;
    } catch (error) {
      console.error("Voice playback failed:", error);
      throw error;
    }
  }

  // Compute RMS envelope from audio buffer at a given time
  function computeRMS(buffer, currentTime, totalDuration) {
    const channelData = buffer.getChannelData(0);
    const sampleRate = buffer.sampleRate;
    const startSample = Math.floor(currentTime * sampleRate);
    const windowSize = Math.floor(0.05 * sampleRate); // 50ms window
    const endSample = Math.min(startSample + windowSize, channelData.length);

    if (startSample >= endSample) return 0;

    let sum = 0;
    for (let i = startSample; i < endSample; i++) {
      sum += channelData[i] * channelData[i];
    }
    return Math.sqrt(sum / (endSample - startSample));
  }

  // Stop current voice playback
  function stopVoice() {
    // Native playback: cut the line in the backend. The finished event
    // arrives on the session channel, but this session is retired here
    // so late messages cannot resurrect a state the user ended.
    if (app.nativeVoice && app.nativeVoice.active) {
      const session = app.nativeVoice;
      session.active = false;
      app.nativeVoice = null;
      invoke("stop_voice").catch(() => { /* the backend stopping anyway */ });
      if (session.options && session.options.onEnd) session.options.onEnd();
      // Retiring the session means the backend's later "finished" event is
      // ignored by the guard above — so nothing else would ever settle
      // speakNative's promise. Every awaiter would hang forever: the welcome
      // tour awaits each line and froze mid-step (Skip/Escape dead too)
      // whenever Next was pressed while a line was still speaking. Resolve
      // here with `true` ("handled natively") so the line is simply over —
      // `false` would fall through to Web Audio and synthesise the stopped
      // line all over again.
      if (session.settle) session.settle(true);
      if (app.state === AppState.SPEAKING) setAppState(AppState.COMPLETED);
      return;
    }
    if (app.currentVoicePlayback) {
      const { source, progressInterval, onEnd } = app.currentVoicePlayback;
      if (progressInterval) clearInterval(progressInterval);
      try {
        source.stop();
      } catch (e) {
        // Already stopped
      }
      // Call onEnd callback to reset button UI
      if (onEnd) onEnd();
      app.currentVoicePlayback = null;
      if (app.state === AppState.SPEAKING) {
        setAppState(AppState.COMPLETED);
      }
    }
  }

  // One stop for every voice path. `cancelAllPending` (a new send) and the
  // chat Stop button both land here; until now this name was called but
  // never defined, which threw a ReferenceError mid-stop.
  function stopVoicePlayback() {
    stopVoice();
  }

  // Pause current voice playback
  function pauseVoice() {
    if (app.currentVoicePlayback && app.audioContext) {
      app.currentVoicePlayback.source.stop();
      app.currentVoicePlayback.pausedAt = app.audioContext.currentTime - app.currentVoicePlayback.startTime;
      if (app.state === AppState.SPEAKING) {
        setAppState(AppState.COMPLETED, { paused: true });
      }
    }
  }

  // Resume voice playback
  async function resumeVoice() {
    if (!app.currentVoicePlayback) return;
    const { buffer, gainNode, pausedAt, onEnd, onProgress, volume } = app.currentVoicePlayback;
    const ctx = ensureAudioContext();
    const source = ctx.createBufferSource();
    source.buffer = buffer;
    source.connect(gainNode);
    gainNode.connect(ctx.destination);
    source.start(0, pausedAt);
    app.currentVoicePlayback.source = source;
    app.currentVoicePlayback.startTime = ctx.currentTime - pausedAt;
    delete app.currentVoicePlayback.pausedAt;

    // Transition back to SPEAKING
    setAppState(AppState.SPEAKING);

    source.onended = () => {
      if (app.currentVoicePlayback?.progressInterval) clearInterval(app.currentVoicePlayback.progressInterval);
      app.currentVoicePlayback = null;
      if (onEnd) onEnd();
      if (app.state === AppState.SPEAKING) {
        setAppState(AppState.COMPLETED);
      }
    };
  }

  /* ---------------- native playback (rodio, in the backend) ----------------
     WebKit's AudioContext carried digital silence on real hardware, so on
     the desktop the backend synthesizes and plays through rodio itself and
     reports progress over a Channel. The Web Audio path below stays as the
     automatic fallback (audio device missing, synthesis failure, preview). */
  async function speakNative(messageId, text, voiceId, options = {}) {
    let channel;
    try {
      channel = new (window.__TAURI__.core.Channel)();
    } catch {
      return false;
    }
    const session = { messageId, channel, active: true, options };
    app.nativeVoice = session;

    return new Promise((resolve) => {
      // stopVoice() must be able to settle this promise: it retires the
      // session, after which the "finished" event below is ignored and
      // nobody would resolve. See stopVoice for the failure this caused.
      session.settle = resolve;
      channel.onmessage = (msg) => {
        if (!session.active) return; // a newer line took over
        if (msg && msg.event === "rms") {
          // The ambient animation follows the backend's loudness readings.
          window.dispatchEvent(new CustomEvent("ambient:audio", { detail: msg.value }));
          if (options.onProgress) options.onProgress(0, 0, 0);
          return;
        }
        if (msg && msg.event === "finished") {
          session.active = false;
          if (app.nativeVoice === session) app.nativeVoice = null;
          if (msg.error) {
            console.warn("Native voice failed:", msg.error);
            resolve(false); // fall back to Web Audio
            return;
          }
          if (options.onEnd) options.onEnd();
          if (app.state === AppState.SPEAKING) setAppState(AppState.COMPLETED);
          resolve(true);
        }
      };
      if (app.state === AppState.COMPLETED || app.state === AppState.IDLE) {
        setAppState(AppState.SPEAKING, { messageId, voiceId });
      }
      invoke("speak_voice", { text, voice: voiceId, volume: app.voiceVolume, onEvent: channel })
        .then(() => {
          // Flip the speaker button to its stop state while audio plays.
          if (options.onProgress) options.onProgress(0, 0, 0);
        })
        .catch((error) => {
          // Device open failure or an older backend — Web Audio still works.
          console.warn("Native voice unavailable:", error);
          session.active = false;
          if (app.nativeVoice === session) app.nativeVoice = null;
          resolve(false);
        });
    });
  }

  // Synthesize and play voice for a message
  async function synthesizeAndPlay(messageId, text, voiceId, options = {}) {
    // Desktop first: the backend streams through rodio. Only if that
    // reports failure does the Web Audio fallback below run.
    if (hasTauri) {
      const handled = await speakNative(messageId, text, voiceId, options);
      if (handled) return;
    }

    const cacheKey = `${messageId}|${voiceId}`;
    let audioBuffer = app.voiceCache.get(cacheKey);

    if (!audioBuffer) {
      if (options.onLoading) options.onLoading(true);
      try {
        audioBuffer = await invoke("synthesize_voice", { text, voice: voiceId });
        app.voiceCache.set(cacheKey, audioBuffer);
      } finally {
        if (options.onLoading) options.onLoading(false);
      }
    }

    if (audioBuffer) {
      // A caller may have moved on while the line was being synthesised
      // (the welcome tour skips a step mid-sentence). Starting playback
      // then would drop audio onto whatever is on screen next, so check
      // for a change of heart at the last possible moment.
      if (typeof options.shouldAbort === "function" && options.shouldAbort()) return;

      // Transition to SPEAKING state
      if (app.state === AppState.COMPLETED || app.state === AppState.IDLE) {
        setAppState(AppState.SPEAKING, { messageId, voiceId });
      }
      
      await playVoice(audioBuffer, {
        volume: app.voiceVolume,
        onEnd: () => {
          if (options.onEnd) options.onEnd();
          // Return to COMPLETED when playback ends
          if (app.state === AppState.SPEAKING) {
            setAppState(AppState.COMPLETED);
          }
        },
        onProgress: options.onProgress,
      });
    }
  }

  // Expose synthesizeAndPlay on app object for modules like welcome.js
  app.synthesizeAndPlay = synthesizeAndPlay;
  // …and the matching stop, so a caller that moves on mid-sentence (the
  // welcome tour skipping a step) can cut the line off cleanly.
  app.stopVoice = stopVoice;

  // Make sure Jerry can actually speak. The Phonon voice model
  // (~65 MB) is fetched on demand through the one command that already
  // backs the Settings download button, so both paths share a single
  // implementation. Never rejects: a missing backend or a failed
  // download just comes back as `ready: false` and the caller stays
  // silent rather than breaking.
  app.ensureVoiceAssets = async function ensureVoiceAssets() {
    const isReady = async () => {
      try {
        const status = await invoke("get_voice_assets_status");
        return !!(status && status.status === "ready");
      } catch {
        return false;
      }
    };

    if (await isReady()) {
      // The files being on disk is not the same as the model being in
      // memory. Warm it now (the tour's greeting awaits this promise),
      // so the first line starts speaking instead of waiting out a load.
      if (hasTauri) {
        try {
          await invoke("warm_voice");
        } catch (error) {
          console.warn("Voice warm:", error);
        }
      }
      return { ready: true };
    }

    // The browser preview has no backend to download through.
    if (!hasTauri) return { ready: false, reason: "preview" };

    const el = $("toast");
    try {
      const channel = new (window.__TAURI__.core.Channel)();
      // Long timeout: the toast stays up for the whole download and its
      // text is rewritten in place so the entrance animation does not
      // restart on every progress tick.
      toast("Downloading Jerry's voice — about 65 MB…", 180000);
      channel.onmessage = (progress) => {
        if (!progress || !progress.total) return;
        const pct = Math.round((progress.received / progress.total) * 100);
        if (el && !el.hidden) el.textContent = `Downloading Jerry's voice… ${pct}%`;
      };
      await invoke("download_voice_assets", { channel });
    } catch (error) {
      console.warn("Voice assets:", error);
      toast("Jerry's voice couldn't be downloaded. The tour will run quietly.");
      return { ready: false, reason: "failed" };
    }

    const ready = await isReady();
    toast(ready ? "Jerry's voice is ready." : "Jerry's voice isn't ready yet.");
    return { ready };
  };

  // Load voice settings from the shared settings store (localStorage
  // mirrors whatever the backend holds, so this stays synchronous).
  function loadVoiceSettings() {
    const stored = readStoredSettings();
    app.voiceEnabled = stored.voice_enabled;
    app.voiceAutoPlay = stored.voice_auto_play;
    app.voiceDefaultVoice = stored.voice_default;
    app.voiceVolume = stored.voice_volume;
    app.voiceSink = stored.voice_sink_id;
  }

  // Download voice assets with progress
  async function downloadVoiceAssets() {
    const btn = $("genVoiceDownload");
    const hint = $("genVoiceHint");
    btn.disabled = true;
    btn.textContent = "Downloading…";
    if (hint) {
      hint.hidden = false;
      hint.textContent = "Downloading voice model (~65 MB)…";
    }

    try {
      const channel = new (window.__TAURI__.core.Channel)();
      channel.onmessage = (progress) => {
        const pct = progress.total > 0 ? Math.round((progress.received / progress.total) * 100) : 0;
        if (btn) btn.textContent = `Downloading… ${pct}%`;
        if (hint) hint.textContent = `Downloading voice model… ${pct}%`;
      };
      await invoke("download_voice_assets", { channel });
      app.voiceEnabled = true;
      $("genVoiceEnabled").checked = true;
      saveVoiceSettings();
      updateVoiceUI();
      btn.textContent = "Download voice model (~65 MB)";
      btn.hidden = true;
      if (hint) hint.hidden = true;
      toast("Voice model downloaded. Voice is ready.");
    } catch (error) {
      btn.disabled = false;
      btn.textContent = "Download voice model (~65 MB)";
      if (hint) hint.textContent = "Download failed. Click to retry.";
      toast(typeof error === "string" ? error : "Couldn't download voice model.");
    }
  }

  // Save voice settings through the shared save path (backend first,
  // localStorage mirror always) — one write covers every key.
  function saveVoiceSettings() {
    return saveUserSettings();
  }

  // Update voice UI based on enabled state
  function updateVoiceUI() {
    const enabled = app.voiceEnabled;
    const hint = $("genVoiceHint");
    const downloadBtn = $("genVoiceDownload");
    const voiceRow = document.querySelectorAll("#genOverlay .gen-voice-row");
    const autoPlayCheck = $("genVoiceAutoPlay").parentElement;
    const volumeRow = document.querySelector("#genOverlay #genVoiceVolume").parentElement;

    if (hint) hint.hidden = enabled;
    if (downloadBtn) downloadBtn.hidden = enabled;
    voiceRow.forEach(row => row.style.opacity = enabled ? "1" : "0.5");
    if (autoPlayCheck) autoPlayCheck.style.opacity = enabled ? "1" : "0.5";
    if (volumeRow) volumeRow.style.opacity = enabled ? "1" : "0.5";
    $("genVoiceAutoPlay").disabled = !enabled;
    $("genVoiceVolume").disabled = !enabled;
    document.querySelectorAll("#genOverlay [data-voice]").forEach(btn => btn.disabled = !enabled);
  }

  /* ---------------- update check ---------------- */

  // Non-blocking update check. Runs once per session after app enters.
  // Shows a subtle banner if an update is available.
  let updateCheckDone = false;
  async function checkForUpdate() {
    if (updateCheckDone) return;
    updateCheckDone = true;

    try {
      const info = await invoke("check_update");
      if (!info || !info.update_available) return;

      // Build update banner
      const banner = document.createElement("div");
      banner.className = "update-banner";
      banner.setAttribute("role", "status");
      banner.setAttribute("aria-live", "polite");
      banner.innerHTML = `
        <span class="update-banner-text">
          Jerry ${info.latest_version} is available
          ${info.is_arch_package ? " — update via <code>pacman -Syu jerry-ai-desktop-bin</code>" : ""}
        </span>
        <button class="update-banner-btn" aria-label="View release notes">
          Release notes
        </button>
        <button class="update-banner-dismiss" aria-label="Dismiss">×</button>
      `;

      // Wire buttons
      const notesBtn = banner.querySelector(".update-banner-btn");
      const dismissBtn = banner.querySelector(".update-banner-dismiss");

      if (info.notes_url) {
        notesBtn.onclick = () => invoke("open_external_link", info.notes_url);
      } else {
        notesBtn.hidden = true;
      }
      dismissBtn.onclick = () => banner.remove();

      // Insert at top of main content
      const main = $("main");
      if (main) {
        main.insertBefore(banner, main.firstChild);
      }
    } catch (error) {
      // Update check failed silently — never block the user.
      console.debug("Update check failed:", error);
    }
  }

  /* ---------------- gate (create passcode / unlock) ---------------- */

  function setGateBusy(busy) {
    const btn = $("gateBtn");
    btn.disabled = busy;
    btn.textContent = busy
      ? "One moment…"
      : $("passcodeConfirm").hidden
        ? "Unlock Jerry"
        : "Continue";
  }

  function setBackgroundInert(inert) {
    for (const id of ["sidebar", "main"]) {
      const element = $(id);
      if (element) element.inert = inert;
    }
  }

  function showGateError(message) {
    const el = $("gateError");
    el.textContent = message;
    el.hidden = false;
    setGateSpectrumError();
  }

  function clearGateError() {
    $("gateError").hidden = true;
    resetGateSpectrum();
  }

  function showGate(mode) {
    const creating = mode === "create";
    document.body.classList.add("locked");
    setBackgroundInert(true);
    $("gate").hidden = false;
    $("gateTitle").textContent = creating ? "Create your passcode" : "Welcome back.";
    $("gateSub").textContent = creating
      ? "Choose a passcode to protect your conversations on this computer."
      : "Your conversations are waiting.";
    $("passcodeConfirm").hidden = !creating;
    $("gateBtn").textContent = creating ? "Continue" : "Unlock Jerry";
    // The show/hide control belongs to the unlock screen only (§6).
    $("passcodePeek").hidden = creating;
    $("passcode").type = "password";
    $("passcodePeek").textContent = "Show passcode";
    $("passcodePeek").setAttribute("aria-pressed", "false");
    $("gateNote").textContent = creating
      ? "There is no password reset — choose something you'll remember."
      : "Your passcode protects your conversations and never leaves this computer.";
    $("passcode").value = "";
    $("passcodeConfirm").value = "";
    clearGateError();
    setGateBusy(false);
    setTimeout(() => $("passcode").focus(), 60);
  }

  async function handleGateSubmit(event) {
    event.preventDefault();
    const creating = !$("passcodeConfirm").hidden;
    const passcode = $("passcode").value.trim();
    if (!passcode) return showGateError("Please enter a passcode.");
    if (creating) {
      if (passcode.length < 4) return showGateError("Please use at least 4 characters.");
      if (passcode !== $("passcodeConfirm").value.trim())
        return showGateError("Those passcodes don't match.");
    }

    setGateBusy(true);
    clearGateError();
    try {
      if (creating) {
        await invoke("create_passcode", { passcode });
        $("gate").hidden = true;
        startWizard({ models: {} });
        startEngineSetup();
      } else {
        const snapshot = await invoke("unlock_app", { passcode });
        $("gate").hidden = true;
        if (snapshot.setup_complete) {
          enterApp(snapshot);
        } else {
          startWizard(snapshot);
          startEngineSetup();
        }
      }
    } catch (error) {
      showGateError(
        typeof error === "string"
          ? error
          : "Jerry couldn't unlock. Please check your passcode and try again.",
      );
      $("passcode").select();
    } finally {
      setGateBusy(false);
    }
  }

  /* ---------------- first-run model wizard ---------------- */

  function showWizardError(message) {
    const el = $("wizardError");
    el.textContent = message;
    el.hidden = false;
  }

  function showPicked(path) {
    const el = $("pickedFile");
    const name = basename(path);
    el.textContent = `Selected: ${name}`;
    el.hidden = false;
  }

  function updateWizardNext() {
    const model = WIZARD[app.wizard.step];
    // Either the wizard's own pick, or a file/download that already landed
    // in Jerry's storage (the config knows about those).
    const picked = !!app.wizard.models[model.key] || modelIsConfigured(model);
    const btn = $("wizardNext");
    btn.disabled = model.required && !picked;
    btn.textContent =
      app.wizard.step === WIZARD.length - 1 ? "Finish setup" : "Continue";
  }

  function renderWizardStep() {
    const model = WIZARD[app.wizard.step];
    const single = WIZARD.length === 1;
    $("wizardStep").hidden = single;
    // With the step label hidden the progress row holds only the
    // engine status — center it so it doesn't hang off the left edge.
    document
      .querySelector(".wizard-progress")
      .classList.toggle("is-single", single);
    if (!single) {
      $("wizardStep").textContent = `Step ${app.wizard.step + 1} of ${WIZARD.length}`;
    }
    $("wizardTitle").textContent = model.stepTitle;
    $("wizardSub").textContent = model.stepSub;
    $("wizardModelName").textContent = model.label;
    $("wizardModelDesc").textContent = model.desc;
    $("wizardDot").style.background = model.dot;
    $("skipBtn").hidden = model.required;
    $("wizardError").hidden = true;
    $("pickedFile").hidden = true;

    if (app.wizard.models[model.key]) showPicked(app.wizard.models[model.key]);

    const link = $("downloadLink");
    link.hidden = false;
    link.onclick = (event) => {
      event.preventDefault();
      openDownloadPopup(model.key);
    };

    updateWizardNext();

    // Move focus to the step title so screen readers announce the new step.
    $("wizardTitle").focus();
  }

  function startWizard(snapshot) {
    app.wizard.step = 0;
    app.wizard.models = Object.assign({}, (snapshot && snapshot.models) || {});
    $("wizard").hidden = false;
    renderWizardStep();
  }

  function advanceWizard() {
    if (app.wizard.step < WIZARD.length - 1) {
      app.wizard.step += 1;
      renderWizardStep();
    } else {
      finishSetup();
    }
  }

  async function finishSetup() {
    const btn = $("wizardNext");
    btn.disabled = true;
    btn.textContent = "Finishing…";

    // Only setup itself can fail here. Once the wizard is dismissed the
    // user is already in the app, so a later problem must not try to
    // report an error on a dialog that is no longer on screen.
    let snapshot;
    try {
      snapshot = await invoke("complete_setup");
    } catch (error) {
      btn.disabled = false;
      updateWizardNext();
      showWizardError(
        typeof error === "string" ? error : "Jerry couldn't finish setup.",
      );
      return;
    }

    $("wizard").hidden = true;
    // Load settings BEFORE entering app, so welcome tour can check them
    await loadUserSettings();
    // Unlock and render first: the tour points a spotlight at the
    // sidebar, the conversation and the stats panel, none of which are
    // on screen (or out of `inert`) while the wizard is up.
    enterApp(snapshot);

    // The tour is the welcome — a toast underneath it would only crowd
    // the card's buttons, so say it out loud only when there is no tour.
    const willTour = app.welcomeTourEnabled && !app.welcomeTourCompleted;
    if (!willTour) toast("You're all set. Welcome to Jerry.");

    // The tour is a garnish, never a gate. It runs after the app is
    // fully usable and any failure of it is swallowed — the user keeps
    // a working app either way.
    if (willTour) {
      try {
        await runWelcomeTour();
      } catch (error) {
        console.warn("Welcome tour:", error);
      }
    }
  }

  // welcome.js is a classic script that publishes itself on `window`
  // (it declares no ES exports, so `import()` yields an empty namespace
  // — destructuring `startWelcomeTour` from it gives `undefined` and
  // calling that throws). Guard so a missing or broken tour module
  // degrades to "no tour" instead of breaking setup.
  async function runWelcomeTour() {
    const tour = window.startWelcomeTour;
    if (typeof tour !== "function") {
      console.warn("Welcome tour module is not loaded.");
      return null;
    }
    return tour(app);
  }

  async function chooseModelFile() {
    const model = WIZARD[app.wizard.step];
    const btn = $("chooseFileBtn");
    btn.disabled = true;
    try {
      const picked = await invoke("pick_model_file", { model: model.key });
      if (picked) {
        app.wizard.models[model.key] = picked.path;
        showPicked(picked.path);
        updateWizardNext();
        if (picked.notice) toast(picked.notice);
      }
    } catch (error) {
      showWizardError(
        typeof error === "string" ? error : "Jerry couldn't open that file.",
      );
    } finally {
      btn.disabled = false;
    }
  }

  function startEngineSetup() {
    const label = $("engineStatus");
    label.hidden = false;
    label.textContent = "Preparing the model engine…";

    invoke("ensure_engine").catch((error) => console.warn("Engine setup:", error));

    if (app.enginePoll) clearInterval(app.enginePoll);
    let tries = 0;
    app.enginePoll = setInterval(async () => {
      tries += 1;
      try {
        const ready = await invoke("engine_ready");
        if (ready) {
          label.textContent = "Model engine ready";
          clearInterval(app.enginePoll);
          app.enginePoll = null;
          setTimeout(() => {
            label.hidden = true;
          }, 2600);
          return;
        }
      } catch {
        /* keep waiting silently */
      }
      if (tries > 60) {
        clearInterval(app.enginePoll);
        app.enginePoll = null;
        label.textContent = "Model engine will finish later";
        setTimeout(() => {
          label.hidden = true;
        }, 4000);
      }
    }, 2500);
  }

  // Clean up on page unload
  window.addEventListener("beforeunload", cleanupApp);

  /* ---------------- main app ---------------- */

  function upsertSummary(conversation) {
    const summary = {
      id: conversation.id,
      title: conversation.title,
      updated: conversation.updated,
    };
    const index = app.conversations.findIndex((c) => c.id === conversation.id);
    if (index >= 0) app.conversations[index] = summary;
    else app.conversations.unshift(summary);
    app.conversations.sort((a, b) => b.updated - a.updated);
  }

  function enterApp(snapshot) {
    app.snapshot = snapshot;
    app.conversations = (snapshot.conversations || []).slice();
    document.body.classList.remove("locked");
    setBackgroundInert(false);
    $("wizard").hidden = true;
    $("gate").hidden = true;
    if (app.current) {
      const found = app.conversations.find((c) => c.id === app.current.id);
      if (found) app.current.title = found.title;
    }
    renderSidebar();
    if (app.current) renderConversation(app.current);
    else showEmpty();
    updateModelChip();
    startStatsWatch();
    setTimeout(() => $("input").focus(), 120);
    // Non-blocking update check after the app is fully visible.
    if (hasTauri) checkForUpdate();

    // Settings can only be read from the backend once unlocked, so the
    // ambient animation starts after they land — browser preview
    // included (the module is present either way).
    loadUserSettings().finally(() => initAmbient());

    // A saved Voice Agent mode comes back with the app (Stage 16): the
    // stage shows and the agent starts if everything is set up. The
    // ambient init above already attached behind the stage — app.mode
    // is set before enterApp runs (boot reads it from localStorage).
    if (app.mode === "voice") applyVoiceMode();
  }

  // (Re)attach the ambient animation behind the chat. Safe to call
  // again: an existing controller is destroyed first, and a persisted
  // "off" leaves no canvas behind at all.
  async function initAmbient() {
    if (!window.JerryAmbient || typeof window.JerryAmbient.attach !== "function") return;
    if (app.ambient) {
      app.ambient.destroy();
      app.ambient = null;
    }
    if (!app.ambientEnabled) return;
    try {
      // The animation lives behind whichever screen is active: the chat
      // column, or the voice stage in voice mode (Stage 16 — the plan
      // keeps the ambient canvas behind the stage).
      const host =
        app.mode === "voice" ? $("voiceStage") : $("chatScroller");
      if (!host) return;

      app.ambient = window.JerryAmbient.attach(host, {
        intensity: app.ambientIntensity || "normal"
      });

      // Initialize audio analyzer for voice playback
      await app.ambient.initAudio();

      // Set initial state
      app.ambient.setState('idle');
    } catch (error) {
      console.warn('Failed to initialize ambient animation:', error);
      if (app.ambient) {
        app.ambient.destroy();
        app.ambient = null;
      } else {
        // A controller that failed part-way can leave its canvas behind.
        const host =
          app.mode === "voice" ? $("voiceStage") : $("chatScroller");
        const stray = host && host.querySelector("#ambient-canvas");
        if (stray) stray.remove();
      }
    }
  }

  // The Ambient animation toggle: attach on enable, tear down (canvas
  // included) on disable, and keep the intensity control in step.
  function setAmbientEnabled(enabled) {
    app.ambientEnabled = enabled;
    if (enabled) {
      initAmbient();
    } else if (app.ambient) {
      app.ambient.destroy();
      app.ambient = null;
    }
    syncAmbientControls();
  }

  /* ============================================================
     Voice Agent mode (Stage 16)

     The mode selector swaps the main area for the voice stage; the
     backend agent (voice/agent.rs) runs the wake → listen → think →
     speak loop and reports through a Channel. This section owns the
     wiring: starting/stopping the agent, mapping its events onto the
     shared state machine, and the one-time setup downloads. voice.js
     renders; it never invokes.
     ============================================================ */

  const MODE_KEY = "jerry.mode";
  // The running agent's frontend state. `channel` is the event channel
  // (a real Tauri Channel, or the mock's { onmessage } in preview).
  const voiceAgent = { running: false, channel: null, status: null };

  function readStoredMode() {
    try {
      const value = localStorage.getItem(MODE_KEY);
      return value === "voice" ? "voice" : "chat";
    } catch {
      return "chat";
    }
  }

  function syncModeSwitch() {
    const chat = $("modeChat");
    const voice = $("modeVoice");
    if (chat) chat.setAttribute("aria-selected", String(app.mode === "chat"));
    if (voice) voice.setAttribute("aria-selected", String(app.mode === "voice"));
  }

  // Channel creation that works in both worlds — the same pattern
  // startStatsWatch uses: a real Tauri Channel when present, a plain
  // { onmessage } object the browser mock ticks into.
  function makeEventChannel(onMessage) {
    const Core = window.__TAURI__ && window.__TAURI__.core;
    const channel =
      Core && typeof Core.Channel === "function"
        ? new Core.Channel()
        : { onmessage: null };
    channel.onmessage = onMessage;
    return channel;
  }

  // Show the voice stage (or hand the screen back to the chat). Called
  // by the mode switch and by enterApp when a saved voice mode comes
  // back with the app.
  async function setMode(mode) {
    if (mode !== "chat" && mode !== "voice") return;
    if (mode === app.mode) {
      // Already here. Clicking the active voice tab while the agent is
      // off re-runs the setup check (a soft "try starting again"); the
      // active chat tab does nothing.
      if (mode === "chat" || voiceAgent.running) return;
    }
    app.mode = mode;
    try {
      localStorage.setItem(MODE_KEY, mode);
    } catch {
      /* preview-only storage; ignore failures */
    }
    syncModeSwitch();
    document.body.classList.toggle("voice-mode", mode === "voice");

    if (mode === "voice") {
      $("voiceStage").hidden = false;
      // The ambient canvas moves behind the stage (initAmbient picks
      // the host from app.mode; it is safe to re-attach). Fire-and-
      // forget on purpose: presentation never gates the agent — and
      // initAmbient's initAudio awaits AudioContext.resume(), which
      // can hang forever where no user gesture has reached the context
      // (headless runs). The real app always has a click; the stage
      // must not depend on that.
      initAmbient();
      await ensureVoiceAgent();
    } else {
      await stopVoiceAgent();
      $("voiceStage").hidden = true;
      initAmbient();
      // Hand the shared state machine back to rest. The voice edges
      // added to VALID_TRANSITIONS make every agent state legal here.
      setAppState(AppState.IDLE);
    }
  }

  // Restoring a saved voice mode after unlock: same screen, agent
  // startup included (enterApp already started the ambient init).
  function applyVoiceMode() {
    document.body.classList.add("voice-mode");
    $("voiceStage").hidden = false;
    syncModeSwitch();
    ensureVoiceAgent();
  }

  // Check what is set up, then start the agent — or surface the one-time
  // setup cards and wait.
  async function ensureVoiceAgent() {
    // "Getting ready…" first: the status check + start take a moment,
    // and the off state must never flash in between.
    window.JerryVoice.starting();
    let status;
    try {
      status = await invoke("get_voice_agent_status");
    } catch (error) {
      window.JerryVoice.showError(
        typeof error === "string" ? error : "Jerry couldn't check the voice stage. Please try again."
      );
      return;
    }
    voiceAgent.status = status;
    window.JerryVoice.renderStatus(status);

    if (status.running) {
      voiceAgent.running = true;
      voiceAgent.channel = voiceAgent.channel || makeEventChannel(handleVoiceEvent);
      window.JerryVoice.ready(status);
      return;
    }
    if (!status.mic_available) {
      window.JerryVoice.showError(
        "Jerry couldn't find a microphone. Check that one is connected and allowed, then restart the voice agent."
      );
      return;
    }
    if (!status.stt_ready) {
      // The stage shows the speech-recognition card; its Download
      // button runs downloadSttAssets(), which starts the agent when
      // the files land.
      return;
    }
    if (!status.voice_ready) {
      // Jerry's voice (Phonon) — the same assets the tour downloads.
      return;
    }
    await startVoiceAgent();
  }

  async function startVoiceAgent() {
    if (voiceAgent.running) return;
    const status = voiceAgent.status;
    if (status && (!status.stt_ready || !status.voice_ready || !status.mic_available)) {
      // Setup changed under us — refresh the cards instead of failing.
      await ensureVoiceAgent();
      return;
    }
    voiceAgent.channel = makeEventChannel(handleVoiceEvent);
    try {
      await invoke("start_voice_agent", {
        model: app.selectedModel,
        channel: voiceAgent.channel,
      });
      voiceAgent.running = true;
      window.JerryVoice.ready(voiceAgent.status);
    } catch (error) {
      voiceAgent.channel = null;
      window.JerryVoice.showError(
        typeof error === "string" ? error : "The voice agent couldn't start. Please try again."
      );
    }
  }

  async function stopVoiceAgent() {
    if (!voiceAgent.running) return;
    voiceAgent.running = false;
    voiceAgent.channel = null;
    try {
      await invoke("stop_voice_agent");
    } catch {
      /* stopping a stopped agent is fine */
    }
    window.JerryVoice.stopped();
  }

  // "New voice chat": stop the agent, delete the standing voice
  // session, create a fresh empty one, restart against it. Two-step
  // inline confirm (no native dialog; same pattern as Settings reset)
  // because it throws the conversation away.
  let newChatArmed = false;
  let newChatArmTimer = null;
  async function newVoiceChat() {
    const btn = $("voiceNewBtn");
    if (!newChatArmed) {
      newChatArmed = true;
      if (btn) btn.textContent = "Click again to clear this conversation";
      clearTimeout(newChatArmTimer);
      newChatArmTimer = setTimeout(() => {
        newChatArmed = false;
        if (btn) btn.textContent = "New voice chat";
      }, 4000);
      return;
    }
    newChatArmed = false;
    clearTimeout(newChatArmTimer);
    if (btn) btn.textContent = "New voice chat";
    await stopVoiceAgent();
    try {
      await invoke("reset_voice_conversation");
      toast("Started a fresh voice conversation.");
    } catch (error) {
      toast(
        typeof error === "string" ? error : "Jerry couldn't start a new voice conversation. Please try again."
      );
    }
    voiceAgent.status = null;
    await ensureVoiceAgent();
  }

  // The Talk button: one control, two roles — start the agent when it
  // is off, push-to-talk when it is running.
  function voiceTalk() {
    if (!voiceAgent.running) {
      ensureVoiceAgent();
      return;
    }
    invoke("voice_agent_talk").catch((error) => {
      window.JerryVoice.showError(
        typeof error === "string" ? error : "The voice agent stopped running. Start it again."
      );
    });
  }

  // Agent events → the stage renderer + the shared state machine. The
  // mapping follows the plan: Standby→idle, Listening→receiving,
  // Thinking→thinking, Speaking→speaking; a search passes through the
  // machine's searching state so the ambient animation reacts to it.
  function handleVoiceEvent(event) {
    if (!event || typeof event !== "object") return;
    window.JerryVoice.handleEvent(event);
    switch (event.event) {
      case "state": {
        const map = {
          standby: AppState.IDLE,
          listening: AppState.RECEIVING,
          thinking: AppState.THINKING,
          speaking: AppState.SPEAKING,
        };
        const next = map[event.state];
        if (next) setAppState(next);
        break;
      }
      case "searching":
      // The whole search-detail sequence (results → picked → page →
      // condensing → notes) is still the machine's searching state;
      // setAppState no-ops on a same-state re-entry.
      case "search_results":
      case "search_info":
      case "search_picked":
      case "search_page":
      case "search_condensing":
      case "search_notes":
        setAppState(AppState.SEARCHING);
        break;
      case "error":
        // The stage shows it inline; the shared machine keeps its state
        // (the agent returns to standby on its own and emits a state
        // event, which walks the machine home).
        break;
      default:
        break;
    }
  }

  // ---- one-time setup downloads on the stage ----

  async function downloadSttAssets() {
    window.JerryVoice.sttProgress("Downloading… 0%", true);
    const channel = makeEventChannel((progress) => {
      if (!progress || !progress.total) return;
      const pct = Math.round((progress.received / progress.total) * 100);
      window.JerryVoice.sttProgress(`Downloading… ${pct}%`, true);
    });
    try {
      await invoke("ensure_stt_assets", { channel });
      window.JerryVoice.sttProgress("", false);
      toast("Speech recognition is ready.");
      // Everything is in place now — start the agent.
      voiceAgent.status = null;
      await ensureVoiceAgent();
    } catch (error) {
      window.JerryVoice.sttProgress("", false);
      toast(
        typeof error === "string" ? error : "Speech recognition couldn't be downloaded. Please try again."
      );
    }
  }

  function cancelSttDownload() {
    invoke("cancel_stt_download").catch(() => {});
    window.JerryVoice.sttProgress("", false);
    // The download itself reports the cancellation: its promise
    // rejects with "Download cancelled." and the catch toasts it —
    // one toast, not two.
  }

  async function downloadTtsAssets() {
    window.JerryVoice.ttsProgress("Downloading…");
    const channel = makeEventChannel((progress) => {
      if (!progress || !progress.total) return;
      const pct = Math.round((progress.received / progress.total) * 100);
      window.JerryVoice.ttsProgress(`Downloading… ${pct}%`);
    });
    try {
      await invoke("download_voice_assets", { channel });
      window.JerryVoice.ttsProgress("");
      toast("Jerry's voice is ready.");
      voiceAgent.status = null;
      await ensureVoiceAgent();
    } catch (error) {
      window.JerryVoice.ttsProgress("");
      toast(
        typeof error === "string" ? error : "Jerry's voice couldn't be downloaded. Please try again."
      );
    }
  }



  function showEmpty() {
    app.current = null;
    const empty = $("emptyState");
    $("chatView").hidden = true;
    empty.hidden = false;
    if ($("topTitle")) $("topTitle").textContent = "";

    const hasConversations = app.conversations.length > 0;
    empty.innerHTML = "";

    const mark = document.createElement("div");
    mark.className = "mark-lg";
    mark.setAttribute("aria-hidden", "true");
    empty.appendChild(mark);

    const title = document.createElement("h1");
    title.className = "greet";
    title.textContent = "What would you like to explore?";
    empty.appendChild(title);

    const sub = document.createElement("p");
    sub.className = "sub";
    sub.textContent = "Ask Jerry anything. Your conversations stay on this device.";
    empty.appendChild(sub);

    if (!hasConversations) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "btn-new big empty-new";
      btn.textContent = "New chat";
      btn.onclick = createConversation;
      empty.appendChild(btn);
    }
  }

  // Cancelling the inline delete confirmation (its Cancel button, or
  // Escape) re-renders the sidebar and throws the focused button away —
  // focus would land on <body> and the next Tab would restart from the
  // top of the page. Put it back on the row that owns the confirmation.
  function cancelPendingDelete() {
    const id = app.pendingDelete;
    app.pendingDelete = null;
    renderSidebar();
    if (id) {
      const del = $("convList").querySelector(`[data-conv="${id}"]`);
      if (del) del.focus();
    }
  }

  function renderSidebar() {
    const list = $("convList");
    list.innerHTML = "";
    for (const conversation of app.conversations) {
      const item = document.createElement("li");
      const wrap = document.createElement("div");
      wrap.className = "conv-item";

      const title = document.createElement("span");
      title.className = "conv-title";
      title.textContent = conversation.title || "New chat";

      if (app.pendingDelete === conversation.id) {
        // Inline confirmation strip replaces the row's subtitle area.
        const row = document.createElement("div");
        row.className = "conv-row";
        row.appendChild(title);

        const confirm = document.createElement("div");
        confirm.className = "conv-confirm";

        const text = document.createElement("span");
        text.className = "confirm-text";
        text.textContent = "Delete this chat?";

        const delBtn = document.createElement("button");
        delBtn.type = "button";
        delBtn.className = "confirm-btn confirm-del";
        delBtn.textContent = "Delete";
        delBtn.onclick = (event) => {
          event.stopPropagation();
          deleteConversation(conversation.id);
        };

        const cancelBtn = document.createElement("button");
        cancelBtn.type = "button";
        cancelBtn.className = "confirm-btn confirm-cancel";
        cancelBtn.textContent = "Cancel";
        cancelBtn.onclick = (event) => {
          event.stopPropagation();
          cancelPendingDelete();
        };

        confirm.append(text, delBtn, cancelBtn);
        row.appendChild(confirm);
        wrap.appendChild(row);
      } else {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className =
          "conv-row" + (app.current && app.current.id === conversation.id ? " is-active" : "");
        const sub = document.createElement("span");
        sub.className = "conv-sub";
        sub.textContent = relativeTime(conversation.updated);
        btn.append(title, sub);
        btn.onclick = () => openConversation(conversation.id);

        const delBtn = document.createElement("button");
        delBtn.type = "button";
        delBtn.className = "conv-del";
        delBtn.dataset.conv = conversation.id;
        delBtn.setAttribute("aria-label", `Delete ${conversation.title || "New chat"}`);
        delBtn.innerHTML =
          '<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><path d="M2.5 4h11M6 4V2.7h4V4M3.8 4l.7 9.3h7l.7-9.3"/></svg>';
        delBtn.onclick = (event) => {
          event.stopPropagation();
          app.pendingDelete = conversation.id;
          renderSidebar();
        };

        wrap.append(btn, delBtn);
      }

      item.appendChild(wrap);
      list.appendChild(item);
    }
  }

  function renderConversation(conversation) {
    app.current = conversation;
    const view = $("chatView");
    view.innerHTML = "";
    view.hidden = false;
    $("emptyState").hidden = true;
    if ($("topTitle")) $("topTitle").textContent = conversation.title || "New chat";

    const total = (conversation.messages || []).length;
    (conversation.messages || []).forEach((message, index) => {
      const row = buildMessageRow(message, index, total);
      row.dataset.msgIndex = String(index);
      view.appendChild(row);
    });

    const scroller = $("chatScroller");
    scroller.scrollTop = scroller.scrollHeight;
  }

  // One row per message. Assistant replies are unbubbled reading
  // columns (no avatar, no bubble — designsystem.md §8): markdown
  // paragraphs at a comfortable width with hover-revealed actions.
  function buildMessageRow(message, index, total) {
    const row = document.createElement("div");
    row.className = "msg-row " + (message.role || "assistant");

    if (message.role === "user") {
      const bubble = document.createElement("div");
      bubble.className = "bubble";
      bubble.textContent = message.content;
      row.appendChild(bubble);
      return row;
    }

    if (message.role === "system") {
      // Page context handed to Jerry for a search pick: a compact
      // reference card — never the full page text, which rides along to
      // the model instead of the reading column.
      const card = document.createElement("div");
      card.className = "ref-card";

      const label = document.createElement("span");
      label.className = "ref-card-label";
      label.textContent = message.content.split("\n", 1)[0] || "Page context";

      const titleMatch = /^Title: (.*)$/m.exec(message.content);
      const name = document.createElement("span");
      name.className = "ref-card-title";
      name.textContent = titleMatch ? titleMatch[1] : "";
      name.hidden = !titleMatch;

      card.append(label, name);

      const addrMatch = /^Address: (.*)$/m.exec(message.content);
      if (addrMatch) {
        const open = document.createElement("button");
        open.type = "button";
        open.className = "ref-card-open";
        open.textContent = "Open page";
        open.setAttribute("aria-label", `Open ${addrMatch[1]} in your browser`);
        open.addEventListener("click", () => openExternal(addrMatch[1]));
        card.appendChild(open);
      }

      row.appendChild(card);
      return row;
    }

    const article = document.createElement("article");
    article.className = "reply";

    // Collapsible reasoning, collapsed by default; only rendered when
    // the backend actually stored reasoning content for this message.
    if (message.reasoning) {
      const details = document.createElement("details");
      details.className = "thinking";
      const summary = document.createElement("summary");
      summary.textContent = "Thinking";
      const body = document.createElement("div");
      body.className = "thinking-body";
      body.textContent = message.reasoning;
      details.append(summary, body);
      article.appendChild(details);
    }

    const body = document.createElement("div");
    body.className = "msg-md" + (message.pending ? " typing" : "");
    body.innerHTML = renderMarkdown(message.content, { cache: !message.pending });
    highlightCode(body);
    article.appendChild(body);

    if (!message.pending) {
      // Regenerate only ever applies to the latest reply — the backend
      // refuses anything else, so older replies never offer a button
      // that could only fail.
      const isLatest = index === total - 1;
      article.appendChild(buildActions(isLatest));
    }

    row.appendChild(article);
    return row;
  }

  const ICON_COPY =
    '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.5"><rect x="5.5" y="5.5" width="8" height="8" rx="1.6"/><path d="M10.5 3.5v-1a1.6 1.6 0 0 0-1.6-1.6H4a1.6 1.6 0 0 0-1.6 1.6v4.9c0 .9.7 1.6 1.6 1.6h1"/></svg>';
  const ICON_MORE =
    '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true" fill="currentColor"><circle cx="3.4" cy="8" r="1.2"/><circle cx="8" cy="8" r="1.2"/><circle cx="12.6" cy="8" r="1.2"/></svg>';
  const ICON_REGEN =
    '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M13.5 8a5.5 5.5 0 1 1-1.6-3.9"/><path d="M13.5 2.6V5.4H10.7"/></svg>';
  const ICON_VOICE =
    '<svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5L6 9H2v6h4l5 4V5z"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>';
  const ICON_VOICE_STOP =
    '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true" fill="currentColor"><rect x="4" y="4" width="8" height="8" rx="1"/></svg>';

  function buildActions(isLatest) {
    const bar = document.createElement("div");
    bar.className = "msg-actions";
    bar.innerHTML =
      '<button type="button" class="act-btn" data-act="copy" title="Copy" aria-label="Copy reply">' +
      ICON_COPY +
      "</button>" +
      (isLatest
        ? '<button type="button" class="act-btn" data-act="regenerate" title="Regenerate" aria-label="Regenerate this reply">' +
          ICON_REGEN +
          "</button>"
        : "") +
      '<button type="button" class="act-btn voice-btn" data-act="voice" title="Read aloud" aria-label="Read reply aloud">' +
      ICON_VOICE +
      "</button>" +
      '<button type="button" class="act-btn" data-act="more" title="More actions" aria-label="More actions" aria-haspopup="menu">' +
      ICON_MORE +
      "</button>";
    return bar;
  }

  /* ---------------- message actions ---------------- */

  async function copyText(text, confirmMessage) {
    try {
      await navigator.clipboard.writeText(text);
      toast(confirmMessage);
    } catch {
      // Clipboard API can be unavailable (permissions / plain-browser
      // preview) — fall back to the classic path so Copy always works.
      try {
        const helper = document.createElement("textarea");
        helper.value = text;
        helper.style.position = "fixed";
        helper.style.opacity = "0";
        document.body.appendChild(helper);
        helper.select();
        document.execCommand("copy");
        helper.remove();
        toast(confirmMessage);
      } catch {
        toast("Couldn't copy to the clipboard.");
      }
    }
  }

  let msgMenuTarget = null; // the .reply the open menu belongs to
  let msgMenuOpener = null; // the "more" button that opened it

  function openMsgMenu(button, reply) {
    const menu = $("msgMenu");
    msgMenuTarget = reply;
    msgMenuOpener = button;
    menu.hidden = false;
    const rect = button.getBoundingClientRect();
    const menuWidth = 210;
    let left = rect.right - menuWidth;
    if (left < 8) left = 8;
    let top = rect.bottom + 6;
    if (top + menu.offsetHeight > window.innerHeight - 8) {
      top = rect.top - menu.offsetHeight - 6;
    }
    menu.style.left = left + "px";
    menu.style.top = top + "px";
    menu.querySelector("button").focus();
  }

  function closeMsgMenu() {
    $("msgMenu").hidden = true;
    msgMenuTarget = null;
    msgMenuOpener = null;
  }

  function handleActionClick(event) {
    const button = event.target.closest(".act-btn");
    if (!button) return;
    const reply = button.closest(".reply");
    if (!reply) return;
    if (button.dataset.act === "copy") {
      const text = reply.querySelector(".msg-md").innerText;
      copyText(text, "Copied.");
    } else if (button.dataset.act === "regenerate") {
      const index = Number(reply.closest(".msg-row").dataset.msgIndex);
      regenerateReply(index);
    } else if (button.dataset.act === "voice") {
      const row = reply.closest(".msg-row");
      const index = Number(row.dataset.msgIndex);
      const message = app.current && app.current.messages[index];
      if (message) handleVoiceClick(button, reply, message, index);
    } else if (button.dataset.act === "more") {
      if (!$("msgMenu").hidden && msgMenuTarget === reply) closeMsgMenu();
      else openMsgMenu(button, reply);
    }
  }

  // Handle voice button click on an assistant message
  async function handleVoiceClick(button, reply, message, index) {
    if (!app.voiceEnabled) {
      toast("Voice is disabled. Enable it in Settings → Voice.");
      return;
    }

    const voiceId = app.voiceDefaultVoice;
    const messageId = `${app.current.id}-${index}`;
    const isPlaying = app.currentVoicePlayback && app.currentVoicePlayback.button === button;

    if (isPlaying) {
      // Stop current playback
      stopVoice();
      button.innerHTML = ICON_VOICE;
      button.classList.remove("playing");
      button.title = "Read aloud";
      button.setAttribute("aria-label", "Read reply aloud");
      return;
    }

    // Stop any other playing voice
    stopVoice();

    // Update button to loading state
    button.classList.add("loading");
    button.title = "Loading…";

    try {
      await synthesizeAndPlay(messageId, message.content, voiceId, {
        onLoading: (loading) => {
          button.classList.toggle("loading", loading);
        },
        onProgress: (progress, elapsed, duration) => {
          // Update button to show progress
          button.classList.add("playing");
          button.innerHTML = ICON_VOICE_STOP;
          button.title = "Stop";
          button.setAttribute("aria-label", "Stop playback");
        },
        onEnd: () => {
          button.classList.remove("playing");
          button.innerHTML = ICON_VOICE;
          button.title = "Read aloud";
          button.setAttribute("aria-label", "Read reply aloud");
        },
      });
      button.dataset.voicePlaying = "true";
    } catch (error) {
      button.classList.remove("loading", "playing");
      button.innerHTML = ICON_VOICE;
      button.title = "Read aloud";
      button.setAttribute("aria-label", "Read reply aloud");
      toast(typeof error === "string" ? error : "Couldn't play voice.");
    }
  }

  function wireMsgMenu() {
    $("msgMenu").addEventListener("click", (event) => {
      const button = event.target.closest("button[role='menuitem']");
      if (!button || !msgMenuTarget) return;
      const reply = msgMenuTarget;
      const index = Number(reply.closest(".msg-row").dataset.msgIndex);
      const message = app.current && app.current.messages[index];
      if (button.dataset.act === "copy-md" && message) {
        copyText(message.content || "", "Copied as Markdown.");
      } else if (button.dataset.act === "select") {
        const range = document.createRange();
        range.selectNodeContents(reply.querySelector(".msg-md"));
        const selection = window.getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
      }
      closeMsgMenu();
    });
    document.addEventListener("click", (event) => {
      if ($("msgMenu").hidden) return;
      // Clicks on action buttons toggle the menu themselves — this
      // closer must only react to genuinely outside clicks.
      if (event.target.closest(".act-btn")) return;
      if (!$("msgMenu").contains(event.target)) closeMsgMenu();
    });
  }

  // Delegated chat interactions: links open in the OS browser (the
  // webview must never navigate away), action buttons do their thing.
  function wireChatView() {
    $("chatView").addEventListener("click", (event) => {
      const link = event.target.closest("a[href]");
      if (link) {
        event.preventDefault();
        openExternal(link.getAttribute("href"));
        return;
      }
      handleActionClick(event);
    });
  }

  // Model output may contain links: open them through the OS browser
  // instead of navigating the app webview away from Jerry.
  function openExternal(url) {
    invoke("open_external_link", { url }).catch(() => {
      toast("Couldn't open that link.");
    });
  }

  /* ---------------- user settings (Stage 13) ----------------

     One object covers every preference that has to survive a restart.
     The backend commands (get_settings / save_settings) are
     authoritative once unlocked; localStorage is both the cache read
     before unlock and the fallback when the commands aren't available
     (browser preview), so every path round-trips through the same
     keys and the same defaults. */

  const SETTINGS_DEFAULTS = {
    // ON: search has shipped enabled-by-default since Stage 10 — the
    // default here must match what existing users already have.
    web_search_enabled: true,
    search_max: 8,
    // How long the voice search-details pane lingers on the merged
    // notes (2–10s). Default 2s.
    search_panel_secs: 2,
    stats_default: true,
    ambient_enabled: true,
    ambient_intensity: "normal",
    voice_enabled: false,
    voice_auto_play: false,
    // Jerry's own voice is the default. A saved config keeps whatever
    // the user picked — "builtin" included — this only seeds fresh ones.
    voice_default: "jerryv2",
    voice_volume: 1.0,
    voice_sink_id: "",
    // Welcome tour (Stage 14)
    welcome_tour_completed: false,
    welcome_tour_version: 0,
    welcome_tour_enabled: true,
    welcome_personality: "formal",
  };

  // Same clamps the backend applies, so a stale or hand-edited value
  // never reaches the UI.
  function sanitizeSettings(raw) {
    const source = raw || {};
    const bool = (value, fallback) =>
      typeof value === "boolean" ? value : fallback;
    // Number(null) is 0, which would read as "silent" — treat an
    // absent volume as missing instead.
    const volumeRaw = source.voice_volume;
    const volume =
      volumeRaw === null || volumeRaw === undefined || volumeRaw === ""
        ? NaN
        : Number(volumeRaw);
    const maxResults = Math.round(Number(source.search_max));
    const panelSecs = Math.round(Number(source.search_panel_secs));
    return {
      web_search_enabled: bool(source.web_search_enabled, SETTINGS_DEFAULTS.web_search_enabled),
      search_max:
        Number.isFinite(maxResults) && maxResults >= 1 && maxResults <= 8
          ? maxResults
          : SETTINGS_DEFAULTS.search_max,
      search_panel_secs:
        Number.isFinite(panelSecs) && panelSecs >= 2 && panelSecs <= 10
          ? panelSecs
          : SETTINGS_DEFAULTS.search_panel_secs,
      stats_default: bool(source.stats_default, SETTINGS_DEFAULTS.stats_default),
      ambient_enabled: bool(source.ambient_enabled, SETTINGS_DEFAULTS.ambient_enabled),
      ambient_intensity: ["subtle", "normal", "expressive"].includes(source.ambient_intensity)
        ? source.ambient_intensity
        : SETTINGS_DEFAULTS.ambient_intensity,
      voice_enabled: bool(source.voice_enabled, SETTINGS_DEFAULTS.voice_enabled),
      voice_auto_play: bool(source.voice_auto_play, SETTINGS_DEFAULTS.voice_auto_play),
      voice_default: ["builtin", "jerryv2"].includes(source.voice_default)
        ? source.voice_default
        : SETTINGS_DEFAULTS.voice_default,
      voice_volume:
        Number.isFinite(volume) && volume >= 0 && volume <= 1
          ? volume
          : SETTINGS_DEFAULTS.voice_volume,
      voice_sink_id: typeof source.voice_sink_id === "string" ? source.voice_sink_id : "",
      // Welcome tour (Stage 14) — personality is UI-only (not in backend),
      // so it only lives in localStorage.
      welcome_tour_completed: bool(source.welcome_tour_completed, SETTINGS_DEFAULTS.welcome_tour_completed),
      welcome_tour_version: Number.isFinite(Number(source.welcome_tour_version))
        ? Number(source.welcome_tour_version)
        : SETTINGS_DEFAULTS.welcome_tour_version,
      welcome_tour_enabled: bool(source.welcome_tour_enabled, SETTINGS_DEFAULTS.welcome_tour_enabled),
      welcome_personality: ["formal", "warm", "concise"].includes(source.welcome_personality)
        ? source.welcome_personality
        : SETTINGS_DEFAULTS.welcome_personality,
    };
  }

  // Every read goes through here — the mock backend uses it too, so
  // preview and native see the same shape and the same defaults.
  function readStoredSettings() {
    const get = (key) => {
      try {
        return localStorage.getItem(key);
      } catch {
        return null;
      }
    };
    const searchMax = parseInt(get("jerry.searchMax"), 10);
    const searchPanelSecs = parseInt(get("jerry.searchPanelSecs"), 10);
    const volume = parseFloat(get("jerry.voiceVolume"));
    const welcomeVersion = parseInt(get("jerry.welcomeVersion"), 10);
    return sanitizeSettings({
      web_search_enabled:
        get("jerry.webSearch") === null
          ? SETTINGS_DEFAULTS.web_search_enabled
          : get("jerry.webSearch") === "true",
      search_max: Number.isFinite(searchMax) ? searchMax : SETTINGS_DEFAULTS.search_max,
      search_panel_secs: Number.isFinite(searchPanelSecs)
        ? searchPanelSecs
        : SETTINGS_DEFAULTS.search_panel_secs,
      // "off" is the historical opt-out; anything else (including a
      // legacy "false") means the sidebar default stays on.
      stats_default: get("jerry.statsDefault") !== "off",
      ambient_enabled: get("jerry.ambientEnabled") !== "false",
      ambient_intensity: get("jerry.ambientIntensity") || SETTINGS_DEFAULTS.ambient_intensity,
      voice_enabled: get("jerry.voiceEnabled") === "true",
      voice_auto_play: get("jerry.voiceAutoPlay") === "true",
      voice_default: get("jerry.voiceDefaultVoice") || SETTINGS_DEFAULTS.voice_default,
      voice_volume: Number.isFinite(volume) ? volume : SETTINGS_DEFAULTS.voice_volume,
      voice_sink_id: get("jerry.voiceSink") || "",
      // Welcome tour (Stage 14) — mirrored in localStorage only (not in backend)
      welcome_tour_completed: get("jerry.welcomeCompleted") === "true",
      welcome_tour_version: Number.isFinite(welcomeVersion) ? welcomeVersion : SETTINGS_DEFAULTS.welcome_tour_version,
      welcome_tour_enabled: get("jerry.welcomeEnabled") !== "false",
      welcome_personality: get("jerry.welcomePersonality") || SETTINGS_DEFAULTS.welcome_personality,
    });
  }

  // Mirror all keys at once — used on every save (and after a backend
  // read) so the preview and the next pre-unlock boot see the same
  // values the backend holds.
  function writeStoredSettings(settings) {
    const saved = sanitizeSettings(settings);
    try {
      localStorage.setItem("jerry.webSearch", String(saved.web_search_enabled));
      localStorage.setItem("jerry.searchMax", String(saved.search_max));
      localStorage.setItem("jerry.searchPanelSecs", String(saved.search_panel_secs));
      // "off" (not "false") is what storedStatsDefault() reads.
      localStorage.setItem("jerry.statsDefault", saved.stats_default ? "true" : "off");
      localStorage.setItem("jerry.ambientEnabled", String(saved.ambient_enabled));
      localStorage.setItem("jerry.ambientIntensity", saved.ambient_intensity);
      localStorage.setItem("jerry.voiceEnabled", String(saved.voice_enabled));
      localStorage.setItem("jerry.voiceAutoPlay", String(saved.voice_auto_play));
      localStorage.setItem("jerry.voiceDefaultVoice", saved.voice_default);
      localStorage.setItem("jerry.voiceVolume", String(saved.voice_volume));
      localStorage.setItem("jerry.voiceSink", saved.voice_sink_id);
      // Welcome tour (Stage 14) — mirrored in localStorage only (not in backend)
      localStorage.setItem("jerry.welcomeCompleted", String(saved.welcome_tour_completed));
      localStorage.setItem("jerry.welcomeVersion", String(saved.welcome_tour_version));
      localStorage.setItem("jerry.welcomeEnabled", String(saved.welcome_tour_enabled));
      localStorage.setItem("jerry.welcomePersonality", saved.welcome_personality);
    } catch {
      /* preview-only storage; ignore failures */
    }
  }

  // The full settings object, built from live app state.
  function currentSettings() {
    return sanitizeSettings({
      web_search_enabled: app.webSearchEnabled,
      search_max: app.searchMax,
      search_panel_secs: app.searchPanelSecs,
      stats_default: storedStatsDefault(),
      ambient_enabled: app.ambientEnabled,
      ambient_intensity: app.ambientIntensity,
      voice_enabled: app.voiceEnabled,
      voice_auto_play: app.voiceAutoPlay,
      voice_default: app.voiceDefaultVoice,
      voice_volume: app.voiceVolume,
      voice_sink_id: app.voiceSink,
      // Welcome tour (Stage 14)
      welcome_tour_completed: app.welcomeTourCompleted,
      welcome_tour_version: app.welcomeTourVersion,
      welcome_tour_enabled: app.welcomeTourEnabled,
      welcome_personality: app.welcomePersonality,
    });
  }

  function applySettings(settings) {
    const applied = sanitizeSettings(settings);
    app.webSearchEnabled = applied.web_search_enabled;
    app.searchMax = applied.search_max;
    app.searchPanelSecs = applied.search_panel_secs;
    // The voice stage reads the value from here (it never invokes).
    if (window.JerryVoice) window.JerryVoice.setSearchPanelSecs(applied.search_panel_secs);
    app.ambientEnabled = applied.ambient_enabled;
    app.ambientIntensity = applied.ambient_intensity;
    app.voiceEnabled = applied.voice_enabled;
    app.voiceAutoPlay = applied.voice_auto_play;
    app.voiceDefaultVoice = applied.voice_default;
    app.voiceVolume = applied.voice_volume;
    app.voiceSink = applied.voice_sink_id;
    // Welcome tour (Stage 14)
    app.welcomeTourCompleted = applied.welcome_tour_completed;
    app.welcomeTourVersion = applied.welcome_tour_version;
    app.welcomeTourEnabled = applied.welcome_tour_enabled;
    app.welcomePersonality = applied.welcome_personality;
    // The stats default is applied at boot, before unlock, so the
    // authoritative value has to be in localStorage for next launch.
    writeStoredSettings(applied);
    updateSearchButtonVisibility();
  }

  // Read: backend first, localStorage fallback on any failure (locked,
  // command missing, preview). Never rejects.
  async function loadUserSettings() {
    let settings = null;
    try {
      settings = await invoke("get_settings");
    } catch {
      settings = null;
    }
    if (!settings) settings = readStoredSettings();
    applySettings(settings);
    return sanitizeSettings(settings);
  }

  // Write: send the full object, then mirror whatever comes back (the
  // backend clamps) — including the failure path, so the preview
  // persists without a backend at all. Never rejects.
  async function saveUserSettings() {
    const settings = currentSettings();
    let saved = null;
    try {
      saved = await invoke("save_settings", { settings });
    } catch {
      saved = null;
    }
    const authoritative = sanitizeSettings(saved || settings);
    writeStoredSettings(authoritative);
    return authoritative;
  }

  // Expose saveUserSettings on app object for modules like welcome.js
  app.saveUserSettings = saveUserSettings;

  /* ---------------- Web Search ---------------- */

  function updateSearchButtonVisibility() {
    const btn = $("searchBtn");
    if (!btn) return;
    // Show search button when web search is enabled AND not currently generating
    btn.hidden = !app.webSearchEnabled || generating;
  }

  // Format search results for display
  function renderSearchResults(results) {
    const list = $("searchResults");
    const empty = $("searchEmpty");
    const loading = $("searchLoading");
    const body = $("searchPanelBody");
    const title = $("searchPanelTitle");

    loading.hidden = true;

    if (!results || !results.results || results.results.length === 0) {
      list.innerHTML = "";
      empty.hidden = false;
      empty.textContent = "No results found.";
      return;
    }

    empty.hidden = true;
    title.textContent = `Web search results for "${escapeHtml(results.query)}" (${results.engine_used})`;

    list.innerHTML = results.results.map((r, i) => `
      <li class="search-result" data-index="${i}" tabindex="0" role="button" aria-label="Send result ${i + 1} to Jerry: ${escapeHtml(r.title)}">
        <div class="search-result-title">${escapeHtml(r.title)}</div>
        ${r.snippet ? `<div class="search-result-snippet">${escapeHtml(r.snippet)}</div>` : ""}
        <div class="search-result-meta">
          <span class="search-result-source">${escapeHtml(r.source || "web")}</span>
          <a class="search-result-url" href="${escapeHtml(r.url)}" target="_blank" rel="noopener noreferrer" data-url="${escapeHtml(r.url)}">${escapeHtml(r.url)}</a>
        </div>
      </li>
    `).join("");

    // Only the small URL text under a result opens the browser.
    for (const link of list.querySelectorAll(".search-result-url")) {
      link.addEventListener("click", (event) => {
        event.preventDefault();
        event.stopPropagation();
        openExternal(link.getAttribute("data-url"));
      });
    }

    // Clicking anywhere else on the row sends the result to Jerry: the
    // query and result go out together and the reply streams back.
    for (const item of list.querySelectorAll(".search-result")) {
      const result = results.results[Number(item.dataset.index)];
      if (!result) continue;
      const send = () => sendSearchPickToJerry(result);
      item.addEventListener("click", send);
      item.addEventListener("keydown", (event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          send();
        }
      });
    }
  }

  // Clicking a result sends it to Jerry right away: one message carries the
  // query and the picked result, the page's full text is fetched and stored
  // as context, and the reply streams. Only the URL link opens the browser.
  let searchPickBusy = false;

  async function sendSearchPickToJerry(result) {
    if (searchPickBusy) return;
    // The query that produced this result — captured when the search ran
    // (the composer may have moved on since).
    const query = (app.searchQuery || $("input")?.value || "").trim();
    const message =
      "I picked this search result" +
      (query ? ` for my search "${query}"` : "") +
      `:\n\nTitle: ${result.title}\nAddress: ${result.url}\n` +
      "Read the page and tell me the key points.";

    // Must start from IDLE — same gate as the composer. If a reply is
    // already in flight, say so instead of silently doing nothing.
    if (!setAppState(AppState.RECEIVING, { userMessage: message })) {
      if (app.state !== AppState.IDLE && app.state !== AppState.COMPLETED && app.state !== AppState.ERROR) {
        toast("Jerry is still working on a reply — try again in a moment.");
      }
      return;
    }
    searchPickBusy = true;

    // A page can take a while to answer; after a moment say what's happening.
    const slowFetch = setTimeout(() => toast("Opening that page for Jerry…"), 1500);

    try {
      if (!app.current) {
        const conversation = await invoke("new_conversation");
        app.current = conversation;
        upsertSummary(conversation);
      }

      hideSearchPanel();
      app.searchResults = null;
      app.searchQuery = null;

      const withPick = await invoke("append_message", {
        id: app.current.id,
        role: "user",
        content: message,
      });
      app.current = withPick;
      upsertSummary(withPick);
      renderConversation(withPick);
      renderSidebar();

      // The page's full text is what the model actually reads. If the page
      // can't be opened, a short note goes in instead so the reply says so
      // plainly rather than guessing at contents it never saw.
      let context;
      try {
        const page = await invoke("fetch_page_text", { url: result.url });
        context = buildPageContext(page, result);
      } catch (error) {
        console.warn("page fetch failed:", error);
        context = buildPageContextFailure(result, error);
      }
      clearTimeout(slowFetch);

      const withContext = await invoke("append_message", {
        id: app.current.id,
        role: "system",
        content: context,
      });
      app.current = withContext;
      renderConversation(withContext);

      if (hasTauri) await streamReply();
      else await simulateReply();
    } catch (error) {
      setAppState(AppState.ERROR, { error: String(error) });
      toast(typeof error === "string" ? error : "Jerry couldn't send that message.");
    } finally {
      clearTimeout(slowFetch);
      searchPickBusy = false;
    }
  }

  // Context note stored with the conversation. The `Title:` / `Address:`
  // lines come first — buildMessageRow reads them for the reference card —
  // then the page text the model needs (Rust appends its own marker when
  // the page ran past the limit).
  function buildPageContext(page, result) {
    const title = String(page.title || result.title || "Web page").slice(0, 200);
    return (
      "Page Jerry read\n" +
      `Title: ${title}\n` +
      `Address: ${page.url || result.url}\n\n` +
      page.text
    );
  }

  function buildPageContextFailure(result, error) {
    const reason =
      typeof error === "string" && error.trim() ? error.trim() : "the page could not be fetched.";
    return (
      "Page Jerry could not open\n" +
      `Title: ${String(result.title || "Web page").slice(0, 200)}\n` +
      `Address: ${result.url}\n\n` +
      `Jerry tried to open this page and could not: ${reason} ` +
      "Tell the user you couldn't read the page — do not guess at its contents."
    );
  }

  // Show/hide search panel
  let searchPanelFocusTrap = null;

  function showSearchPanel() {
    const panel = $("searchPanel");
    if (!panel) return;
    panel.hidden = false;
    app.searchPanelOpen = true;
    // Focus the close button for accessibility
    setTimeout(() => $("searchPanelClose")?.focus(), 50);

    // Add focus trap
    searchPanelFocusTrap = (event) => {
      if (event.key === "Tab") {
        const focusableElements = panel.querySelectorAll(
          'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])'
        );
        const firstElement = focusableElements[0];
        const lastElement = focusableElements[focusableElements.length - 1];

        if (event.shiftKey) {
          if (document.activeElement === firstElement) {
            event.preventDefault();
            lastElement.focus();
          }
        } else {
          if (document.activeElement === lastElement) {
            event.preventDefault();
            firstElement.focus();
          }
        }
      } else if (event.key === "Escape") {
        hideSearchPanel();
      }
    };
    document.addEventListener("keydown", searchPanelFocusTrap);
  }

  function hideSearchPanel() {
    const panel = $("searchPanel");
    if (!panel) return;
    panel.hidden = true;
    app.searchPanelOpen = false;
    // Remove focus trap
    if (searchPanelFocusTrap) {
      document.removeEventListener("keydown", searchPanelFocusTrap);
      searchPanelFocusTrap = null;
    }
    // Return focus to search button
    $("searchBtn")?.focus();
  }

  // Perform web search
  async function performWebSearch(query) {
    if (!query.trim()) return;

    const panel = $("searchPanel");
    const loading = $("searchLoading");
    const body = $("searchPanelBody");
    const resultsList = $("searchResults");
    const empty = $("searchEmpty");

    // Show panel with loading state
    panel.hidden = false;
    app.searchPanelOpen = true;
    loading.hidden = false;
    resultsList.innerHTML = "";
    empty.hidden = true;
    $("searchPanelTitle").textContent = "Searching…";

    // Transition to SEARCHING state
    setAppState(AppState.SEARCHING, { query });

    try {
      const response = await invoke("search_web_cmd", {
        query,
        maxResults: app.searchMax,
      });
      app.searchResults = response;
      app.searchQuery = query;
      renderSearchResults(response);
      // Search completed
      setAppState(AppState.COMPLETED, { searchDone: true });
      // Auto-close after a delay
      setTimeout(() => {
        if (app.state === AppState.COMPLETED) {
          setAppState(AppState.IDLE);
        }
      }, 3000);
    } catch (error) {
      loading.hidden = true;
      empty.hidden = false;
      empty.textContent = typeof error === "string" ? error : "Search failed. Please try again.";
      setAppState(AppState.ERROR, { error: String(error), context: "search" });
      setTimeout(() => {
        if (app.state === AppState.ERROR) setAppState(AppState.IDLE);
      }, 2400);
      toast(typeof error === "string" ? error : "Search failed.");
    }
  }

  async function openConversation(id) {
    try {
      const conversation = await invoke("load_conversation", { id });
      renderConversation(conversation);
      renderSidebar();
    } catch (error) {
      toast(
        typeof error === "string"
          ? error
          : "Jerry couldn't open that conversation.",
      );
    }
  }

  async function createConversation() {
    try {
      const conversation = await invoke("new_conversation");
      upsertSummary(conversation);
      renderConversation(conversation);
      renderSidebar();
      $("input").focus();
    } catch (error) {
      toast(
        typeof error === "string" ? error : "Jerry couldn't start a new chat.",
      );
    }
  }

  async function deleteConversation(id) {
    try {
      await invoke("delete_conversation", { id });
      app.conversations = app.conversations.filter((c) => c.id !== id);
      app.pendingDelete = null;
      if (app.current && app.current.id === id) showEmpty();
      renderSidebar();
      toast("Conversation deleted.");
    } catch (error) {
      toast(
        typeof error === "string" ? error : "Jerry couldn't delete that conversation.",
      );
    }
  }

  async function handleSend(event) {
    event.preventDefault();
    // A search pick is mid-flight (its page is still loading) — one
    // conversation, one reply at a time.
    if (searchPickBusy) {
      toast("Jerry is still opening that page.");
      return;
    }
    const input = $("input");
    const content = input.value.trim();
    if (!content) return;

    // Reset stop flag for new message
    stopRequested = false;
    window.__JERRY_STOP_REQUESTED = false;

    // Cancel any in-flight work before starting a new request
    if (app.state !== AppState.IDLE && app.state !== AppState.COMPLETED && app.state !== AppState.ERROR) {
      await cancelAllPending();
    }

    // Must start from IDLE
    if (!setAppState(AppState.RECEIVING, { userMessage: content })) {
      return;
    }

    try {
      if (!app.current) {
        const conversation = await invoke("new_conversation");
        app.current = conversation;
        upsertSummary(conversation);
      }

      // Search results are for the browser only — they never reach the
      // model (the old citation system-message injection is gone). Close
      // the panel and drop the state now that the message is on its way.
      hideSearchPanel();
      app.searchResults = null;
      app.searchQuery = null;

      const updated = await invoke("append_message", {
        id: app.current.id,
        role: "user",
        content,
      });
      app.current = updated;
      upsertSummary(updated);
      input.value = "";
      autosizeDebounced(input);
      setSendReady();
      renderConversation(updated);
      renderSidebar();

      // Get Jerry's reply
      if (hasTauri) await streamReply();
      else await simulateReply();
    } catch (error) {
      setAppState(AppState.ERROR, { error: String(error) });
      toast(typeof error === "string" ? error : "Jerry couldn't save that message.");
    }
  }

  /* ---------------- replies ---------------- */

  // Adds an empty assistant reply to the open conversation and returns
  // helpers that stream markdown into it. Parsing is throttled so fast
  // token streams stay smooth; the saved reply gets the final cached
  // render (with code highlighting) from renderConversation().
  function beginReplyBubble() {
    const conversation = app.current;
    conversation.messages.push({
      role: "assistant",
      content: "",
      ts: Date.now(),
      pending: true,
    });
    renderConversation(conversation);
    const rows = document.querySelectorAll("#chatView .msg-row.assistant");
    const row = rows[rows.length - 1];
    const body = row ? row.querySelector(".msg-md") : null;
    if (body) body.classList.add("typing");
    let latest = "";
    let timer = null;
    const paint = () => {
      timer = null;
      if (!body) return;
      body.innerHTML = renderMarkdown(latest);
      const scroller = $("chatScroller");
      scroller.scrollTop = scroller.scrollHeight;
    };
    return {
      append(text) {
        if (!body) return;
        body.classList.remove("typing");
        latest = text;
        if (!timer) timer = setTimeout(paint, 70);
      },
      finish() {
        if (timer) {
          clearTimeout(timer);
          timer = null;
        }
        if (body) {
          body.classList.remove("typing");
          body.innerHTML = renderMarkdown(latest);
        }
      },
    };
  }

  // Removes an unsaved reply bubble (used when a reply fails outright).
  function dropPendingReply() {
    const conversation = app.current;
    if (!conversation) return;
    conversation.messages = conversation.messages.filter(
      (message) => !message.pending,
    );
    renderConversation(conversation);
  }

  // Ask the local model engine for a reply, streaming tokens as they arrive.
  async function streamReply() {
    const conversation = app.current;
    const view = beginReplyBubble();
    let received = "";
    
    // State: RECEIVING -> THINKING
    if (!setAppState(AppState.THINKING)) return;
    
    try {
      const ready = await invoke("engine_ready");
      if (!ready) {
        toast("Getting the model engine ready — your first reply may take a moment.");
      }

      const args = { id: conversation.id, model: app.selectedModel };
      const Core = window.__TAURI__ && window.__TAURI__.core;
      let updated;
      if (Core && typeof Core.Channel === "function") {
        const channel = new Core.Channel();
        channel.onmessage = (delta) => {
          if (!stats.live) stats.live = { tokens: 0, startedAt: Date.now() };
          stats.live.tokens += 1;
          // State: THINKING -> GENERATING on first token
          if (app.state === AppState.THINKING) {
            setAppState(AppState.GENERATING);
          }
          received += delta;
          view.append(received);
        };
        args.channel = channel;
        updated = await invoke("chat_reply", args);
      } else {
        // No channel support — ask for the finished reply instead.
        updated = await invoke("chat_reply_quiet", {
          id: conversation.id,
          model: app.selectedModel,
        });
      }
      settleLiveSpeed();
      app.current = updated;
      upsertSummary(updated);
      renderConversation(updated);
      renderSidebar();
      const wasStopped = stopRequested;
      
      if (wasStopped) {
        setAppState(AppState.COMPLETED, { stopped: true, partial: received.trim() });
        toast(received.trim() ? "Stopped — the partial reply was kept." : "Stopped.");
      } else {
        setAppState(AppState.COMPLETED);
        announcePhase("complete");
        // Auto-play voice if enabled
        if (app.voiceEnabled && app.voiceAutoPlay) {
          const lastIndex = updated.messages.length - 1;
          const lastMessage = updated.messages[lastIndex];
          if (lastMessage && lastMessage.role === "assistant") {
            const messageId = `${updated.id}-${lastIndex}`;
            synthesizeAndPlay(messageId, lastMessage.content, app.voiceDefaultVoice).catch(() => {
              // Silent fail - don't interrupt the chat flow
            });
          }
        }
      }
    } catch (error) {
      dropPendingReply();
      const wasStopped = stopRequested;
      if (wasStopped && !received.trim()) {
        setAppState(AppState.IDLE);
        return; // a deliberate stop before the first token, not a failure
      }
      setAppState(AppState.ERROR, { error: String(error) });
      dashLastError = typeof error === "string" ? error : "Jerry couldn't get a reply.";
      toast(typeof error === "string" ? error : "Jerry couldn't get a reply.");
    }
  }

  // Browser preview: type out a canned reply so the flow can be seen without
  // a model engine. The app itself always uses streamReply().
  async function simulateReply() {
    const conversation = app.current;
    const view = beginReplyBubble();
    const reply =
      "This is a preview of Jerry's reply — it's typed out here so you can see the flow. Inside the app, a local model answers for real.";
    
    if (!setAppState(AppState.THINKING)) return;
    
    try {
      // The real engine takes a beat before its first token — hold the
      // Thinking… state long enough to see it in the preview too (and to
      // outlast one stats tick, so "Reading your message…" is observable).
      await new Promise((resolve) => setTimeout(resolve, 900));
      
      if (!setAppState(AppState.GENERATING)) return;
      
      let typed = "";
      for (let upTo = 3; upTo <= reply.length + 2; upTo += 3) {
        if (stopRequested) break; // Stop keeps whatever has been typed
        await new Promise((resolve) => setTimeout(resolve, 200));
        if (!stats.live) stats.live = { tokens: 0, startedAt: Date.now() };
        stats.live.tokens += 1;
        typed = reply.slice(0, upTo);
        view.append(typed);
      }
      view.finish();
      if (stopRequested && !typed.trim()) {
        // Stopped before the first character — there is no reply to keep.
        throw "Stopped before the reply began.";
      }
      const updated = await invoke("append_message", {
        id: conversation.id,
        role: "assistant",
        content: stopRequested ? typed : reply,
      });
      settleLiveSpeed();
      const wasStopped = stopRequested;
      
      if (wasStopped) {
        setAppState(AppState.COMPLETED, { stopped: true, partial: typed.trim() });
        toast("Stopped — the partial reply was kept.");
      } else {
        setAppState(AppState.COMPLETED);
        announcePhase("complete");
        // Auto-play voice if enabled (preview mode)
        if (app.voiceEnabled && app.voiceAutoPlay && !wasStopped) {
          const lastIndex = updated.messages.length - 1;
          const lastMessage = updated.messages[lastIndex];
          if (lastMessage && lastMessage.role === "assistant") {
            const messageId = `${updated.id}-${lastIndex}`;
            synthesizeAndPlay(messageId, lastMessage.content, app.voiceDefaultVoice).catch(() => {});
          }
        }
      }
    } catch (error) {
      dropPendingReply();
      const wasStopped = stopRequested;
      if (error === "Stopped before the reply began.") {
        setAppState(AppState.IDLE);
        return; // a deliberate stop, not a failure — no error toast
      }
      setAppState(AppState.ERROR, { error: String(error) });
      dashLastError = typeof error === "string" ? error : "Jerry couldn't get a reply.";
      toast(typeof error === "string" ? error : "Jerry couldn't get a reply.");
    }
  }

  // Regenerate the latest reply: the old reply is dropped (locally and
  // on disk by the backend) and the model re-runs on the same preceding
  // history. Only the latest reply may be regenerated — the guards below
  // mirror the backend's plain-language errors.
  async function regenerateReply(index) {
    const conversation = app.current;
    if (!conversation || app.state !== AppState.IDLE && app.state !== AppState.COMPLETED && app.state !== AppState.ERROR) return;
    const messages = conversation.messages || [];
    if (index < 0 || index >= messages.length) {
      toast("That reply doesn't exist in this conversation.");
      return;
    }
    if (messages[index].role !== "assistant") {
      toast("That message isn't a reply.");
      return;
    }
    if (index !== messages.length - 1) {
      toast("Only the latest reply can be regenerated.");
      return;
    }

    // Cancel any in-flight work
    if (app.state !== AppState.IDLE && app.state !== AppState.COMPLETED && app.state !== AppState.ERROR) {
      await cancelAllPending();
    }

    if (!setAppState(AppState.RECEIVING, { regenerating: true, regenIndex: index })) return;

    // Drop the old reply on screen so the pending bubble takes its
    // place. The copy on disk is untouched until a new reply arrives.
    conversation.messages = messages.slice(0, index);
    const view = beginReplyBubble();
    let received = "";
    
    if (!setAppState(AppState.THINKING)) return;
    
    try {
      const Core = window.__TAURI__ && window.__TAURI__.core;
      const channel =
        Core && typeof Core.Channel === "function"
          ? new Core.Channel()
          : { onmessage: null };
      channel.onmessage = (delta) => {
        if (!stats.live) stats.live = { tokens: 0, startedAt: Date.now() };
        stats.live.tokens += 1;
        if (app.state === AppState.THINKING) {
          setAppState(AppState.GENERATING);
        }
        received += delta;
        view.append(received);
      };
      const updated = await invoke("regenerate_reply", {
        id: conversation.id,
        index,
        model: app.selectedModel,
        channel,
      });
      settleLiveSpeed();
      const wasStopped = stopRequested;
      
      if (wasStopped) {
        setAppState(AppState.COMPLETED, { stopped: true, partial: received.trim(), regenerating: true });
        toast("Stopped — the previous reply was kept.");
      } else {
        setAppState(AppState.COMPLETED);
        announcePhase("complete");
        // Auto-play voice if enabled
        if (app.voiceEnabled && app.voiceAutoPlay && !wasStopped) {
          const lastIndex = updated.messages.length - 1;
          const lastMessage = updated.messages[lastIndex];
          if (lastMessage && lastMessage.role === "assistant") {
            const messageId = `${updated.id}-${lastIndex}`;
            synthesizeAndPlay(messageId, lastMessage.content, app.voiceDefaultVoice).catch(() => {
              // Silent fail - don't interrupt the chat flow
            });
          }
        }
      }
    } catch (error) {
      // The old reply is still on disk — a failed regenerate never
      // touches it — so re-read the conversation to put it back on
      // screen in place of the pending bubble.
      try {
        const fresh = await invoke("load_conversation", { id: conversation.id });
        app.current = fresh;
        renderConversation(fresh);
        renderSidebar();
      } catch {
        dropPendingReply();
      }
      const wasStopped = stopRequested;
      if (wasStopped && !received.trim()) {
        setAppState(AppState.IDLE);
        return; // a deliberate stop, not a failure
      }
      setAppState(AppState.ERROR, { error: String(error) });
      dashLastError = typeof error === "string" ? error : "Jerry couldn't regenerate that reply.";
      toast(typeof error === "string" ? error : "Jerry couldn't regenerate that reply.");
    }
  }

  /* ---------------- model chip ---------------- */

  function modelIsConfigured(model) {
    const models = (app.snapshot && app.snapshot.models) || {};
    return !!models[model.key];
  }

  function updateModelChip() {
    const model = MODELS.find((m) => m.key === app.selectedModel) || MODELS[0];
    $("modelName").textContent = model.label;
    $("chipDot").style.background = model.dot;
    for (const button of document.querySelectorAll('#popover [role="menuitemradio"]')) {
      const key = button.getAttribute("data-model");
      const entry = MODELS.find((m) => m.key === key);
      if (!entry) continue;
      const selected = key === model.key;
      button.setAttribute("aria-checked", selected ? "true" : "false");

      const configured = modelIsConfigured(entry);
      const desc = button.querySelector(".p-desc");
      if (desc) {
        desc.textContent = configured ? entry.desc : "Not set up yet — click to add it";
      }
      const dot = button.querySelector(".p-dot");
      if (dot) dot.classList.toggle("unset", !configured);
    }
    // The stats panel names the selected model too.
    if (stats.last) renderStats(stats.last);
  }

  async function addModel(model) {
    closePopover();
    try {
      const picked = await invoke("pick_model_file", { model: model.key });
      if (!picked) return;
      if (!app.snapshot) app.snapshot = { models: {} };
      if (!app.snapshot.models) app.snapshot.models = {};
      app.snapshot.models[model.key] = picked.path;
      app.selectedModel = model.key;
      localStorage.setItem("jerry.model", app.selectedModel);
      updateModelChip();
      // Choosing a file from the wizard counts as the wizard's pick too.
      if (!$("wizard").hidden) {
        const step = WIZARD[app.wizard.step];
        if (step && step.key === model.key) {
          app.wizard.models[model.key] = picked.path;
          showPicked(picked.path);
          updateWizardNext();
        }
      }
      // A kept-in-place file gets the warning instead of the cheer.
      toast(picked.notice || `${model.label} is ready to use.`);
    } catch (error) {
      toast(typeof error === "string" ? error : "Jerry couldn't use that file.");
    }
  }

  // The closing animation runs on a timer; if the popover is reopened while
  // it's still pending, the stale timer must not hide the fresh popover.
  let closeTimer = null;

  function closePopover() {
    const popover = $("popover");
    if (popover.hidden) return;
    $("modelChip").setAttribute("aria-expanded", "false");
    popover.classList.add("closing");
    clearTimeout(closeTimer);
    closeTimer = setTimeout(() => {
      closeTimer = null;
      popover.hidden = true;
      popover.classList.remove("closing");
    }, 150);
  }

  function positionPopover() {
    const popover = $("popover");
    const anchor = $("modelChip").getBoundingClientRect();
    const width = popover.offsetWidth || 236;
    const height = popover.offsetHeight || 220;
    const left = Math.min(
      Math.max(12, anchor.left),
      window.innerWidth - width - 12,
    );
    // The chip lives in the topbar, so the menu drops DOWN below it.
    // The old "bottom:" math put the menu above the window's top edge
    // (fully off-screen); clamp instead so short windows still fit.
    const top = Math.min(
      anchor.bottom + 8,
      Math.max(12, window.innerHeight - height - 12),
    );
    popover.style.left = `${left}px`;
    popover.style.top = `${top}px`;
    popover.style.bottom = "auto";
  }

  function togglePopover() {
    const popover = $("popover");
    const chip = $("modelChip");
    const expanded = chip.getAttribute("aria-expanded") === "true";
    if (expanded) {
      closePopover();
    } else {
      // Cancel any pending close — this popover is staying open.
      clearTimeout(closeTimer);
      closeTimer = null;
      $("toast").hidden = true;
      chip.setAttribute("aria-expanded", "true");
      popover.hidden = false;
      popover.classList.remove("closing");
      updateModelChip();
      positionPopover();
      // Menu behaviour: opening lands focus on the first item, and the
      // Escape handler below hands it back to the chip that opened it.
      const firstItem = popover.querySelector('button[role="menuitemradio"]');
      if (firstItem) firstItem.focus();
    }
  }

  /* ---------------- developer mode ---------------- */

  async function renderDevPanel() {
    const panel = $("devPanel");
    try {
      const info = await invoke("debug_info");
      panel.textContent = JSON.stringify(info, null, 2);
    } catch (error) {
      panel.textContent = "debug_info failed: " + error;
    }
  }

  /* ---------------- model downloads ---------------- */

  // The popup's current job: which file, how big, how much room is left.
  let download = null; // { key, name, url, bytes, free, canceled }

  function formatBytes(bytes) {
    if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1)} GB`;
    if (bytes >= 1e6) return `${Math.round(bytes / 1e6)} MB`;
    if (bytes >= 1e3) return `${Math.round(bytes / 1e3)} KB`;
    return `${bytes} bytes`;
  }

  async function openDownload(url) {
    if (!url) return toast("The download link will be added here soon.");
    if (hasTauri) {
      try {
        await invoke("open_external_link", { url });
      } catch (error) {
        toast(
          typeof error === "string" ? error : "Jerry couldn't open that link."
        );
      }
    } else window.open(url, "_blank");
  }

  /** Open the "Ready to download?" popup for a model key (or `gemma_mtp`). */
  async function openDownloadPopup(key) {
    const entry = MODEL_DOWNLOADS[key];
    if (!entry) return toast("The download link will be added here soon.");
    closePopover();

    const model = MODELS.find((m) => m.key === key);
    download = {
      key,
      name: model ? model.label : "Gemma MTP speed-up file",
      url: entry.url,
      bytes: entry.bytes,
      free: null,
      canceled: false,
    };

    try {
      download.free = await invoke("get_free_space");
    } catch (error) {
      // Still usable without the number — the file size alone is honest.
      download.free = null;
    }

    showDownloadConfirm();
    $("dlOverlay").hidden = false;
    $("dlStart").focus();

    // Add ESC key handler to close download popup
    downloadEscHandler = (event) => {
      if (event.key === "Escape") {
        closeDownloadPopup();
      }
    };
    document.addEventListener("keydown", downloadEscHandler);
  }

  function showDownloadConfirm() {
    $("dlTitle").textContent = "Ready to download?";
    $("dlModelName").textContent = download.name;
    const facts = [formatBytes(download.bytes)];
    if (download.free !== null) {
      facts.push(`${formatBytes(download.free)} free on this computer`);
    }
    $("dlFacts").textContent = facts.join(" · ");

    const short = download.free !== null && download.free < download.bytes;
    $("dlWarn").hidden = !short;
    if (short) {
      $("dlWarn").textContent =
        `You'll need ${formatBytes(download.bytes)} free, but only ` +
        `${formatBytes(download.free)} is free. Free up some space and try again.`;
    }

    $("dlActions").hidden = false;
    $("dlProgressView").hidden = true;
    $("dlClose").hidden = false;
    $("dlStart").disabled = short;
    // The speed-up extra belongs to Gemma's popup only; picking a file makes
    // sense for the four catalog models, not for the extra.
    $("dlMtp").hidden = download.key !== "gemma";
    $("dlPick").hidden = download.key === "gemma_mtp";
    $("dlBrowser").hidden = false;
  }

  function renderDownloadProgress(received, total) {
    const pct =
      total > 0 ? Math.min(100, Math.round((received / total) * 100)) : 0;
    $("dlBarFill").style.width = `${pct}%`;
    $("dlStatus").textContent =
      total > 0
        ? `${pct}% — ${formatBytes(received)} of ${formatBytes(total)}`
        : `${formatBytes(received)} so far`;
  }

  async function startDownload() {
    if (!download) return;
    $("dlActions").hidden = true;
    $("dlWarn").hidden = true;
    $("dlProgressView").hidden = false;
    $("dlClose").hidden = true;
    $("dlCancel").disabled = false;
    $("dlTitle").textContent = "Downloading…";
    renderDownloadProgress(0, download.bytes);
    download.canceled = false;

    try {
      let outcome;
      if (hasTauri) {
        const channel = new window.__TAURI__.core.Channel();
        channel.onmessage = (progress) =>
          renderDownloadProgress(progress.received, progress.total);
        outcome = await invoke("download_model", {
          model: download.key,
          url: download.url,
          channel,
        });
      } else {
        outcome = await simulateDownload();
        if (outcome.status === "completed") {
          // Preview only: the real backend records the finished file itself,
          // so tell the mock the same thing before the popup closes.
          outcome = await invoke("download_model", {
            model: download.key,
            url: download.url,
          });
        }
      }

      if (outcome.status === "completed") finishDownload(outcome.path);
      else closeDownloadPopup(); // canceled — nothing to report
    } catch (error) {
      toast(
        typeof error === "string"
          ? error
          : "The download didn't finish — please try again."
      );
      showDownloadConfirm();
    }
  }

  /** Browser preview: walks the same progress bar with page-side timers. */
  function simulateDownload() {
    return new Promise((resolve) => {
      const total = download.bytes;
      const ticks = 10;
      let step = 0;
      const advance = () => {
        if (!download || download.canceled) {
          return resolve({ status: "canceled" });
        }
        step += 1;
        renderDownloadProgress(Math.round((total * step) / ticks), total);
        if (step >= ticks) {
          return resolve({
            status: "completed",
            path: `/home/you/.local/share/com.jerryai.jerry/models/${download.key}.gguf`,
          });
        }
        setTimeout(advance, 130);
      };
      setTimeout(advance, 130);
    });
  }

  function finishDownload(path) {
    const { key, name } = download;
    closeDownloadPopup();
    if (key === "gemma_mtp") {
      toast("The extra file was saved to Jerry's storage.");
      return;
    }
    if (!app.snapshot) app.snapshot = { models: {} };
    if (!app.snapshot.models) app.snapshot.models = {};
    app.snapshot.models[key] = path;
    app.selectedModel = key;
    localStorage.setItem("jerry.model", key);
    updateModelChip();
    // A download straight from the wizard counts as the wizard's pick.
    if (!$("wizard").hidden) {
      const model = WIZARD[app.wizard.step];
      if (model && model.key === key) {
        app.wizard.models[key] = path;
        showPicked(path);
        updateWizardNext();
      }
    }
    toast(`${name} is ready to use.`);
  }

  let downloadEscHandler = null;

  function closeDownloadPopup() {
    if (download) download.canceled = true;
    $("dlOverlay").hidden = true;
    if (downloadEscHandler) {
      document.removeEventListener("keydown", downloadEscHandler);
      downloadEscHandler = null;
    }
    download = null;
  }

  /* ---------------- stats sidebar ---------------- */

  // `phase` is where a reply is from the UI's own point of view (the app
  // knows when it sent a prompt and when the first token arrived);
  // `live` counts streamed tokens so the in-flight speed is honest.
  const stats = { watching: false, phase: null, live: null, last: null, lastTps: null, target: null };

  // One stats channel for the app's lifetime; the backend starts its
  // poller on the first call and pushes a snapshot every half second.
  function startStatsWatch() {
    if (stats.watching) return;
    stats.watching = true;
    const Core = window.__TAURI__ && window.__TAURI__.core;
    const channel =
      Core && typeof Core.Channel === "function"
        ? new Core.Channel()
        : { onmessage: null }; // browser preview: the mock ticks into this
    channel.onmessage = (payload) => renderStats(payload);
    invoke("watch_stats", { channel }).catch(() => {
      stats.watching = false;
    });
    // The slider target lets the sidebar tell "backed off by RAM" apart
    // from "that's just the setting".
    invoke("get_advanced")
      .then((settings) => {
        stats.target = (settings && settings.target_ctx) || null;
        refreshStats();
      })
      .catch(() => {});
  }

  function renderStats(snapshot) {
    stats.last = snapshot;
    const model = MODELS.find((m) => m.key === app.selectedModel) || MODELS[0];
    $("statModel").textContent = model.label;

    if (!snapshot || !snapshot.running) {
      $("statSpeed").textContent = "—";
      $("statRoom").textContent = "—";
      $("statUsed").textContent = "—";
      $("statBarFill").style.width = "0%";
      $("statBackoff").hidden = true;
      // A reply can be underway before the engine reports as running
      // (it's still starting) — the busy strip still wins over the note.
      $("statIdle").hidden = stats.phase !== null;
      renderBusyStrip(snapshot);
      return;
    }
    $("statIdle").hidden = true;

    const ctx = snapshot.ctx || 0;
    const used = snapshot.used || 0;
    // RAM forced the engine below the user's slider target — say so in
    // plain words instead of letting the smaller number confuse.
    $("statBackoff").hidden = !(stats.target && ctx > 0 && ctx < stats.target);
    $("statRoom").textContent = `${ctx.toLocaleString()} tokens`;
    $("statUsed").textContent =
      `${used.toLocaleString()} of ${ctx.toLocaleString()} tokens`;
    $("statBarFill").style.width =
      ctx > 0 ? `${Math.min(100, Math.round((used / ctx) * 100))}%` : "0%";

    // Speed: a live average while a reply streams, else the engine's own
    // measured rate from /metrics.
    let tps = null;
    if (stats.live && stats.live.tokens > 0) {
      const seconds = (Date.now() - stats.live.startedAt) / 1000;
      if (seconds > 0.4) tps = stats.live.tokens / seconds;
    } else if (typeof snapshot.gen_tps === "number" && snapshot.gen_tps > 0) {
      tps = snapshot.gen_tps;
    }
    if (tps !== null) stats.lastTps = tps;
    $("statSpeed").textContent =
      stats.lastTps !== null ? `${stats.lastTps.toFixed(1)} t/s` : "—";

    renderBusyStrip(snapshot);
    // The dashboard mirrors every live number while it's open.
    refreshDashboard();
  }

  // The busy strip: reading the prompt (with progress when the engine
  // reports it) versus writing the reply.
  //
  // The same phase is mirrored into #srStatus as coarse steps — "reading",
  // "writing", "complete" — never as the percentage, which changes on every
  // poll and would read out as a stream of numbers. The strip itself lives
  // in the collapsible performance panel, so it cannot be the only way a
  // screen reader learns that work is happening.
  let announcedPhase = null;

  function announcePhase(phase) {
    if (phase === announcedPhase) return;
    announcedPhase = phase;
    const text =
      phase === "reading"
        ? "Reading your message…"
        : phase === "writing"
          ? "Writing a reply…"
          : phase === "complete"
            ? "Reply complete."
            : "";
    const box = $("srStatus");
    if (box && box.textContent !== text) box.textContent = text;
  }

  function renderBusyStrip(snapshot) {
    const box = $("statProcessing");
    if (stats.phase === "reading") {
      box.hidden = false;
      const total = (snapshot && snapshot.prefill_total) || 0;
      const done = (snapshot && snapshot.prefill_done) || 0;
      $("statProcText").textContent =
        total > 0 && done > 0 && done < total
          ? `Reading your message… ${Math.min(99, Math.round((done / total) * 100))}%`
          : "Reading your message…";
      announcePhase("reading");
    } else if (
      stats.phase === "writing" ||
      (stats.phase === null && snapshot && snapshot.processing)
    ) {
      box.hidden = false;
      $("statProcText").textContent = "Writing a reply…";
      announcePhase("writing");
    } else {
      box.hidden = true;
    }
  }

  // Re-render as soon as a reply's phase changes — the strip must appear
  // the moment you send, not up to half a second later on the next poll.
  // With no telemetry yet there is still a phase to show, so render the
  // strip on its own rather than skipping it entirely.
  function refreshStats() {
    if (stats.last) renderStats(stats.last);
    else renderBusyStrip(null);
  }

  // Fold the in-flight average into the shown speed just before the live
  // counters are cleared, so the final number never depends on a tick.
  function settleLiveSpeed() {
    if (stats.live && stats.live.tokens > 0) {
      const seconds = (Date.now() - stats.live.startedAt) / 1000;
      if (seconds > 0.4) stats.lastTps = stats.live.tokens / seconds;
    }
  }

  function setStatsVisible(visible, persist = true) {
    document.body.classList.toggle("stats-on", visible);
    $("statsToggle").setAttribute("aria-expanded", String(visible));
    $("statsToggle").setAttribute(
      "aria-label",
      visible ? "Hide performance" : "Show performance",
    );
    // Narrow windows start with the panel closed (see applyNarrowDefaults)
    // — that must not overwrite the preference made at a wider width.
    if (!persist) return;
    try {
      localStorage.setItem("jerry.stats", visible ? "on" : "off");
    } catch {
      /* preview-only storage; ignore failures */
    }
  }

  // Below this width the sidebars float over the conversation instead of
  // sitting beside it (designsystem.md §5), so starting the session with
  // them open would cover the chat. Close them for the session without
  // touching the preferences saved at a wider width.
  const NARROW_W = 1024;
  const isNarrow = () => window.innerWidth <= NARROW_W;

  function applyNarrowDefaults() {
    if (!isNarrow()) return;
    // The welcome tour opens the panels so its spotlights have something
    // to land on, and restores the user's own layout when it finishes —
    // a resize mid-tour must not collapse them behind its back.
    if (document.body.classList.contains("touring")) return;
    document.body.classList.add("side-hidden");
    if (document.body.classList.contains("stats-on")) {
      setStatsVisible(false, false);
    }
  }

  /* ---------------- advanced settings ---------------- */

  let advanced = null; // last loaded Advanced-panel values

  function formatTokens(value) {
    return `${Number(value).toLocaleString()} tokens`;
  }

  let advancedFromGeneral = false;

  async function openAdvanced() {
    try {
      advanced = await invoke("get_advanced");
    } catch (error) {
      toast(typeof error === "string" ? error : "Jerry couldn't read that setting.");
      return;
    }
    const kv = advanced.kv_quant || "auto";
    for (const button of document.querySelectorAll("#advOverlay .seg button")) {
      button.setAttribute("aria-checked", String(button.dataset.kv === kv));
    }
    const ctx = advanced.target_ctx || 4096;
    $("advCtx").value = String(ctx);
    $("advCtxOut").textContent = formatTokens(ctx);
    const condense = advanced.condense_max_tokens || 7000;
    $("advCondense").value = String(condense);
    $("advCondenseOut").textContent = formatTokens(condense);
    $("advError").hidden = true;
    if (advancedFromGeneral) {
      // The Advanced panel sits on its own; the General settings dialog
      // must not stay above it and swallow clicks.
      $("genOverlay").hidden = true;
    }
    $("advOverlay").hidden = false;
    $("advDone").focus();
  }

  function closeAdvanced() {
    $("advOverlay").hidden = true;
    if (advancedFromGeneral) {
      advancedFromGeneral = false;
      openGeneral();
      return;
    }
    $("advBtn").focus();
  }

  async function saveAdvanced() {
    const checked = document.querySelector('#advOverlay .seg button[aria-checked="true"]');
    const kvQuant = checked ? checked.dataset.kv : "auto";
    const targetCtx = Number($("advCtx").value);
    const condenseMaxTokens = Number($("advCondense").value);
    try {
      advanced = await invoke("save_advanced", { kvQuant, targetCtx, condenseMaxTokens });
      stats.target = targetCtx;
      refreshStats();
      $("advError").hidden = true;
      toast("Saved. The memory setting applies the next time the model starts.");
    } catch (error) {
      $("advError").hidden = false;
      $("advError").textContent =
        typeof error === "string" ? error : "Jerry couldn't save that setting.";
    }
  }

  /* ---- persistent memories (Screen I companion) ---- */

  // The loaded list stays in memory between renders; mutations re-fetch
  // from the backend (source of truth) instead of patching locally.
  let memories = [];
  let memQuery = "";
  let memShowSuperseded = false;
  let memForgetArmed = null;
  let memForgetTimer = null;
  let memPurgeArmed = false;
  let memPurgeTimer = null;

  function memParseTagsInput(value) {
    return String(value || "")
      .split(",")
      .map((tag) => tag.trim())
      .filter(Boolean)
      .slice(0, 16);
  }

  function memFormatDate(ms) {
    try {
      return new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" }).format(
        new Date(ms)
      );
    } catch {
      return "";
    }
  }

  function memVisibleEntries() {
    const query = memQuery.trim().toLowerCase();
    const terms = query.split(/\s+/).filter(Boolean);
    return memories.filter((entry) => {
      if (!memShowSuperseded && entry.status !== "active") return false;
      if (!terms.length) return true;
      const haystack = `${entry.text} ${(entry.tags || []).join(" ")}`.toLowerCase();
      return terms.some((term) => haystack.includes(term));
    });
  }

  function memUpdateCount() {
    const active = memories.filter((entry) => entry.status === "active").length;
    const superseded = memories.length - active;
    $("memCount").textContent =
      memories.length === 0
        ? "No memories yet"
        : `${active} ${active === 1 ? "memory" : "memories"}` +
          (superseded ? ` · ${superseded} replaced` : "");
  }

  const MEM_ICONS = {
    edit: '<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L9 17l-4 1 1-4Z"/></svg>',
    replace:
      '<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M7 16V4"/><path d="M4 13l3 3 3-3"/><path d="M17 8v12"/><path d="M14 11l3-3 3 3"/></svg>',
    forget:
      '<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 7h16"/><path d="M9 7V4h6v3"/><path d="M6 7l1.2 14a2 2 0 0 0 2 1.8h5.6a2 2 0 0 0 2-1.8L18 7"/></svg>',
  };

  function memClearForgetArm() {
    memForgetArmed = null;
    if (memForgetTimer) clearTimeout(memForgetTimer);
    memForgetTimer = null;
    for (const button of document.querySelectorAll('#memList [data-act="forget"]')) {
      button.classList.remove("is-confirming");
      button.setAttribute("aria-label", "Forget this memory");
      button.title = "Forget";
    }
  }

  function memClearPurgeArm() {
    memPurgeArmed = false;
    if (memPurgeTimer) clearTimeout(memPurgeTimer);
    memPurgeTimer = null;
    const button = $("memPurge");
    button.classList.remove("is-confirming");
    button.textContent = "Forget replaced memories";
  }

  function memShowError(message) {
    const error = $("memError");
    error.textContent = message;
    error.hidden = false;
  }

  function memClearError() {
    $("memError").hidden = true;
  }

  function memMakeButton(act, icon, label, extraClass) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = `icon-btn-sm ${extraClass || ""}`.trim();
    button.dataset.act = act;
    button.innerHTML = MEM_ICONS[act] || icon || "";
    button.setAttribute("aria-label", label);
    button.title = label;
    return button;
  }

  function memBuildEntry(entry) {
    const item = document.createElement("li");
    item.className = "mem-entry";
    item.dataset.status = entry.status;
    item.dataset.id = entry.id;

    const main = document.createElement("div");
    main.className = "mem-entry-main";

    const text = document.createElement("p");
    text.className = "mem-entry-text";
    text.textContent = entry.text;
    main.appendChild(text);

    const meta = document.createElement("div");
    meta.className = "mem-entry-meta";
    for (const tag of entry.tags || []) {
      const chip = document.createElement("span");
      chip.className = "mem-tag";
      chip.textContent = tag;
      meta.appendChild(chip);
    }
    const updated = document.createElement("span");
    updated.className = "mem-updated";
    updated.textContent = `Updated ${memFormatDate(entry.updated_at_ms)}`;
    meta.appendChild(updated);
    if (entry.status === "superseded") {
      const badge = document.createElement("span");
      badge.className = "mem-badge";
      badge.textContent = "Replaced";
      meta.appendChild(badge);
    }
    main.appendChild(meta);
    item.appendChild(main);

    const actions = document.createElement("div");
    actions.className = "mem-entry-actions";
    if (entry.status === "active") {
      actions.appendChild(memMakeButton("edit", null, "Edit this memory"));
      actions.appendChild(memMakeButton("replace", null, "Replace with a newer fact"));
    }
    actions.appendChild(memMakeButton("forget", null, "Forget this memory", "mem-forget"));
    item.appendChild(actions);

    // Inline edit / replace form (shared, mode decides the command).
    const edit = document.createElement("div");
    edit.className = "mem-edit";
    edit.hidden = true;
    edit.innerHTML = `
      <textarea class="mem-input mem-edit-text" rows="2" maxlength="4000" aria-label="Memory text"></textarea>
      <input class="mem-input mem-edit-tags" type="text" maxlength="300" placeholder="Tags, comma separated" aria-label="Tags" />
      <div class="mem-edit-row">
        <button type="button" class="btn-ghost mem-edit-cancel">Cancel</button>
        <button type="button" class="btn-primary mem-edit-save">Save</button>
      </div>`;
    item.appendChild(edit);

    return item;
  }

  function renderMemories() {
    const list = $("memList");
    list.textContent = "";
    const visible = memVisibleEntries();
    $("memEmpty").hidden = visible.length !== 0;
    $("memEmpty").textContent = memQuery.trim()
      ? "No memories match that search."
      : "Jerry doesn't remember anything yet.";
    for (const entry of visible) {
      list.appendChild(memBuildEntry(entry));
    }
    memUpdateCount();
  }

  async function reloadMemories() {
    const list = await invoke("memory_list");
    memories = Array.isArray(list && list.entries) ? list.entries : [];
    renderMemories();
  }

  async function openMemory() {
    memClearError();
    memQuery = "";
    $("memSearch").value = "";
    $("memShowSuperseded").checked = memShowSuperseded;
    syncSwitch($("memShowSuperseded"));
    try {
      await reloadMemories();
    } catch (error) {
      memShowError(typeof error === "string" ? error : "Jerry couldn't read his memories.");
    }
    // Memories open from the settings dialog; hide it while we're on top,
    // exactly like the Advanced panel does.
    $("genOverlay").hidden = true;
    $("memOverlay").hidden = false;
    $("memAddText").focus();
  }

  function closeMemory() {
    $("memOverlay").hidden = true;
    memClearForgetArm();
    memClearPurgeArm();
    openGeneral();
    $("genMemoryOpen").focus();
  }

  async function memHandleAction(button) {
    const item = button.closest(".mem-entry");
    const id = item && item.dataset.id;
    const entry = memories.find((candidate) => candidate.id === id);
    if (!entry) return;
    const act = button.dataset.act;

    if (act === "edit" || act === "replace") {
      const edit = item.querySelector(".mem-edit");
      const textArea = item.querySelector(".mem-edit-text");
      const tagsInput = item.querySelector(".mem-edit-tags");
      const saveButton = item.querySelector(".mem-edit-save");
      textArea.value = entry.text;
      tagsInput.value = (entry.tags || []).join(", ");
      saveButton.textContent = act === "replace" ? "Replace" : "Save";
      edit.dataset.mode = act;
      edit.hidden = false;
      textArea.focus();
      return;
    }

    if (act === "forget") {
      if (memForgetArmed !== id) {
        memClearForgetArm();
        memForgetArmed = id;
        button.classList.add("is-confirming");
        button.setAttribute("aria-label", "Click again to forget this memory");
        button.title = "Click again to forget";
        memForgetTimer = setTimeout(memClearForgetArm, 4000);
        return;
      }
      memClearForgetArm();
      try {
        await invoke("memory_delete", { id });
        await reloadMemories();
        toast("Memory forgotten.");
      } catch (error) {
        memShowError(typeof error === "string" ? error : "Jerry couldn't forget that memory.");
      }
    }
  }

  async function memSaveInlineEdit(edit) {
    const item = edit.closest(".mem-entry");
    const id = item && item.dataset.id;
    const text = item.querySelector(".mem-edit-text").value;
    const tags = memParseTagsInput(item.querySelector(".mem-edit-tags").value);
    const mode = edit.dataset.mode || "edit";
    memClearError();
    try {
      if (mode === "replace") {
        await invoke("memory_supersede", { oldId: id, newText: text, newTags: tags });
        toast("Memory replaced. The old one stays in the Replaced list.");
      } else {
        await invoke("memory_update", { id, text, tags });
        toast("Memory updated.");
      }
      await reloadMemories();
    } catch (error) {
      memShowError(typeof error === "string" ? error : "Jerry couldn't save that memory.");
    }
  }

  // "Reset to recommended" in the Advanced panel: target context back to
  // the standing recommendation (first-run sizing, held to the
  // standing 20k–80k preferences), KV quality back to Auto, and the
  // page-notes budget back to its default.
  async function resetAdvanced() {
    try {
      advanced = await invoke("reset_advanced");
      const kv = advanced.kv_quant || "auto";
      for (const button of document.querySelectorAll("#advOverlay .seg button")) {
        button.setAttribute("aria-checked", String(button.dataset.kv === kv));
      }
      const ctx = advanced.target_ctx || 4096;
      $("advCtx").value = String(ctx);
      $("advCtxOut").textContent = formatTokens(ctx);
      const condense = advanced.condense_max_tokens || 7000;
      $("advCondense").value = String(condense);
      $("advCondenseOut").textContent = formatTokens(condense);
      toast("Reset to the recommended context, memory quality, and page-notes detail.");
    } catch (error) {
      toast(typeof error === "string" ? error : "Jerry couldn't reset the settings.");
    }
  }

  /* ---------------- general settings (Screen I) ---------------- */

  function storedStatsDefault() {
    try {
      return localStorage.getItem("jerry.statsDefault") !== "off";
    } catch {
      return true;
    }
  }

  // role=switch checkboxes mirror their checked state for assistive
  // technology on every change and on every dialog sync.
  function syncSwitch(element) {
    if (element) element.setAttribute("aria-checked", String(!!element.checked));
  }

  // Ambient group: toggle state, intensity selection (dimmed when the
  // animation is off), and the read-only reduced-motion notice.
  function syncAmbientControls() {
    const toggle = $("genAmbientEnabled");
    if (toggle) {
      toggle.checked = app.ambientEnabled;
      syncSwitch(toggle);
    }
    for (const button of document.querySelectorAll("#genOverlay [data-ambient]")) {
      button.setAttribute("aria-checked", String(button.dataset.ambient === app.ambientIntensity));
      button.disabled = !app.ambientEnabled;
      button.setAttribute("aria-disabled", String(!app.ambientEnabled));
    }
    const motion = $("genAmbientMotion");
    if (motion) {
      motion.textContent = window.matchMedia("(prefers-reduced-motion: reduce)").matches
        ? "Your system prefers reduced motion — the animation stays still."
        : "Motion follows your system setting.";
    }
  }

  function syncSearchMaxControls() {
    for (const button of document.querySelectorAll("#genOverlay [data-searchmax]")) {
      button.setAttribute(
        "aria-checked",
        String(Number(button.dataset.searchmax) === app.searchMax)
      );
    }
  }

  function syncSearchPanelControls() {
    for (const button of document.querySelectorAll("#genOverlay [data-searchpanelsecs]")) {
      button.setAttribute(
        "aria-checked",
        String(Number(button.dataset.searchpanelsecs) === app.searchPanelSecs)
      );
    }
  }

  // Playback-device picker: only offered when the browser can both
  // enumerate outputs and route a context to one, and only when there
  // is actually something to choose besides the system default.
  async function populateAudioDevices() {
    const row = $("genAudioDeviceRow");
    const select = $("genAudioDevice");
    if (!row || !select) return;
    row.hidden = true;
    try {
      if (!navigator.mediaDevices || typeof navigator.mediaDevices.enumerateDevices !== "function") return;
      const AudioCtx = window.AudioContext || window.webkitAudioContext;
      if (!AudioCtx || typeof AudioCtx.prototype.setSinkId !== "function") return;
      const devices = (await navigator.mediaDevices.enumerateDevices()).filter(
        (device) => device.kind === "audiooutput"
      );
      if (devices.length < 2) return; // only the system default — nothing to pick
      select.innerHTML = "";
      const fallback = document.createElement("option");
      fallback.value = "";
      fallback.textContent = "System default";
      select.appendChild(fallback);
      devices.forEach((device, index) => {
        const option = document.createElement("option");
        option.value = device.deviceId;
        option.textContent = device.label || `Device ${index + 1}`;
        select.appendChild(option);
      });
      select.value = app.voiceSink || "";
      if (select.selectedIndex < 0) {
        // The saved device is gone — fall back to the system default.
        select.selectedIndex = 0;
        app.voiceSink = "";
      }
      row.hidden = false;
      applyVoiceSink();
    } catch {
      row.hidden = true;
    }
  }

  // Route the existing playback context to the saved device; a fresh
  // context picks the sink up in ensureAudioContext().
  async function applyVoiceSink() {
    try {
      if (!app.audioContext) return;
      if (typeof app.audioContext.setSinkId !== "function") return;
      await app.audioContext.setSinkId(app.voiceSink || "");
    } catch {
      /* the browser refused the device — the system default stays */
    }
  }

  async function openGeneral() {
    const theme = window.JerryTheme.get();
    for (const button of document.querySelectorAll("#genOverlay .gen-theme-seg button")) {
      button.setAttribute("aria-checked", String(button.dataset.genTheme === theme));
    }
    $("genStatsDefault").checked = storedStatsDefault();
    syncSwitch($("genStatsDefault"));
    $("genWebSearch").checked = app.webSearchEnabled;
    syncSwitch($("genWebSearch"));

    // Ambient + results-per-search controls
    syncAmbientControls();
    syncSearchMaxControls();
    syncSearchPanelControls();

    // Load voice settings
    loadVoiceSettings();
    $("genVoiceEnabled").checked = app.voiceEnabled;
    syncSwitch($("genVoiceEnabled"));
    $("genVoiceAutoPlay").checked = app.voiceAutoPlay;
    syncSwitch($("genVoiceAutoPlay"));
    $("genVoiceVolume").value = String(app.voiceVolume);
    $("genVoiceVolumeOut").textContent = `${Math.round(app.voiceVolume * 100)}%`;
    for (const button of document.querySelectorAll("#genOverlay [data-voice]")) {
      button.setAttribute("aria-checked", String(button.dataset.voice === app.voiceDefaultVoice));
    }
    updateVoiceUI();
    populateAudioDevices();

    // Welcome tour controls (Stage 14)
    const welcomeEnabled = $("genWelcomeEnabled");
    if (welcomeEnabled) {
      welcomeEnabled.checked = app.welcomeTourEnabled;
      syncSwitch(welcomeEnabled);
    }
    for (const button of document.querySelectorAll("#genOverlay [data-welcome]")) {
      button.setAttribute("aria-checked", String(button.dataset.welcome === app.welcomePersonality));
    }

    $("genOverlay").hidden = false;
    // Focus without scrolling: .gen-card is the scroll container, and
    // focusing the bottom Done button would open the dialog already
    // scrolled past Appearance. (preventScroll + explicit reset for
    // engines that ignore the option.)
    $("genDone").focus({ preventScroll: true });
    const genCard = $("genOverlay").querySelector(".gen-card");
    if (genCard) genCard.scrollTop = 0;
  }

  function closeGeneral() {
    $("genOverlay").hidden = true;
    $("advBtn").focus();
  }

  // "Reset settings to defaults" (two-step, no native dialogs): every
  // UserSettings field back to its documented default, theme back to
  // System, the animation re-attached from scratch — then the dialog
  // re-syncs so each control shows what was just restored.
  async function resetUserSettings() {
    applySettings(SETTINGS_DEFAULTS);
    window.JerryTheme.set("system");
    await initAmbient();
    try {
      if (app.audioContext && typeof app.audioContext.setSinkId === "function") {
        await app.audioContext.setSinkId("");
      }
    } catch {
      /* nothing to route to yet — the system default is the default */
    }
    await saveUserSettings();
    await openGeneral();
    toast("Settings reset to defaults.");
  }

  // The Advanced dashboard workspace (Screen H). The dashboard module
  // (web/dashboard.js) owns the views; app.js shows/hides the shell,
  // fetches the real numbers, and hands them over on every refresh.
  // Nothing here is invented: absent data renders as "not measured yet".
  let dashOpen = false;
  let dashTimer = null;
  let dashTelemetry = null; // { records } from get_telemetry
  let dashAdvanced = null;  // from get_advanced
  let dashLastError = null; // plain-language failure of the latest request

  async function fetchDashboardExtras() {
    const [telemetry, advanced] = await Promise.all([
      invoke("get_telemetry").catch(() => null),
      invoke("get_advanced").catch(() => null),
    ]);
    if (telemetry && Array.isArray(telemetry.records)) dashTelemetry = telemetry;
    if (advanced) dashAdvanced = advanced;
  }

  function buildDashboardData() {
    const model = MODELS.find((m) => m.key === app.selectedModel) || MODELS[0];
    const snapshot = stats.last;
    const configured = modelIsConfigured(model);
    const ctx = snapshot && snapshot.ctx ? snapshot.ctx : 0;
    const starting = stats.phase !== null && !(snapshot && snapshot.running);
    return {
      model: { name: model.label, configured },
      engine: {
        running: !!(snapshot && snapshot.running),
        starting,
        // The sidebar's "memory was tight" condition, reused verbatim.
        backoff: !!(stats.target && ctx > 0 && ctx < stats.target),
      },
      stats: snapshot || null,
      tps: stats.lastTps,
      advanced: dashAdvanced,
      telemetry: dashTelemetry,
      lastError: dashLastError,
    };
  }

  function refreshDashboard() {
    if (!dashOpen || !window.JerryDashboard) return;
    window.JerryDashboard.render(buildDashboardData());
  }

  async function openAdvancedDashboard() {
    const overlay = $("dashOverlay");
    if (!overlay.hidden) return;
    dashOpen = true;
    overlay.hidden = false;
    requestAnimationFrame(() => overlay.classList.add("open"));
    if (window.JerryDashboard) window.JerryDashboard.mount($("dashRoot"));
    await fetchDashboardExtras();
    refreshDashboard();
    // Numbers move while the workspace is open: re-pull telemetry (new
    // requests can land) on a slow tick; live stats arrive via renderStats.
    dashTimer = setInterval(async () => {
      await fetchDashboardExtras();
      refreshDashboard();
    }, 3000);
    $("dashClose").focus();
  }

  function closeAdvancedDashboard() {
    const overlay = $("dashOverlay");
    if (overlay.hidden) return;
    dashOpen = false;
    if (dashTimer) {
      clearInterval(dashTimer);
      dashTimer = null;
    }
    overlay.classList.remove("open");
    overlay.hidden = true;
    if (window.JerryDashboard) window.JerryDashboard.destroy();
    $("advDashBtn").focus();
  }

  /* ---------------- wiring ---------------- */

  /* ---------------- keyboard focus containment ----------------

     Every modal surface declares aria-modal="true", which tells assistive
     technology that Tab cannot reach the page behind it. That promise is
     only kept if something enforces it, so these helpers cycle focus
     inside whichever dialog is on top. */

  // Listed in DOM order: later surfaces paint above earlier ones, so the
  // last visible entry is the one the user is actually looking at.
  // Bare ids on purpose — $() is getElementById, not querySelector.
  const MODAL_SELECTORS = ["gate", "wizard", "dlOverlay", "advOverlay", "genOverlay", "memOverlay", "dashOverlay"];

  const FOCUSABLE_SELECTOR =
    'a[href], button:not([disabled]), input:not([disabled]), ' +
    'select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

  function openModalSurface() {
    let topmost = null;
    for (const selector of MODAL_SELECTORS) {
      const el = $(selector);
      if (el && !el.hidden && el.getClientRects().length > 0) topmost = el;
    }
    return topmost;
  }

  // Returns true when it has handled Tab (focus was moved and the default
  // must be suppressed), false when Tab should behave normally.
  function trapTabInModal(event) {
    const modal = openModalSurface();
    if (!modal) return false;

    const items = Array.from(modal.querySelectorAll(FOCUSABLE_SELECTOR)).filter(
      (el) => !el.closest("[hidden]") && el.getClientRects().length > 0,
    );
    if (items.length === 0) return false;

    const first = items[0];
    const last = items[items.length - 1];
    const active = document.activeElement;

    // Focus is outside the dialog, or nowhere at all: pull it in rather
    // than letting Tab escape into the page behind.
    if (!modal.contains(active)) {
      event.preventDefault();
      (event.shiftKey ? last : first).focus();
      return true;
    }
    if (event.shiftKey && active === first) {
      event.preventDefault();
      last.focus();
      return true;
    }
    if (!event.shiftKey && active === last) {
      event.preventDefault();
      first.focus();
      return true;
    }
    return false;
  }

  function wireEvents() {
    $("gateForm").addEventListener("submit", handleGateSubmit);
    // Show/hide the passcode on the unlock screen (designsystem §6).
    $("passcodePeek").addEventListener("click", () => {
      const input = $("passcode");
      const showing = input.type === "text";
      input.type = showing ? "password" : "text";
      $("passcodePeek").textContent = showing ? "Show passcode" : "Hide passcode";
      $("passcodePeek").setAttribute("aria-pressed", String(!showing));
      input.focus();
    });

    $("chooseFileBtn").addEventListener("click", chooseModelFile);
    $("wizardNext").addEventListener("click", advanceWizard);
    $("skipBtn").addEventListener("click", advanceWizard);

    $("dlStart").addEventListener("click", startDownload);
    $("dlCancel").addEventListener("click", async () => {
      $("dlCancel").disabled = true;
      if (download) download.canceled = true; // stops the browser preview
      if (hasTauri) {
        try {
          await invoke("cancel_download");
        } catch (error) {
          // The running download resolves on its own either way.
        }
      }
    });
    $("dlClose").addEventListener("click", closeDownloadPopup);
    $("dlPick").addEventListener("click", () => {
      const key = download && download.key;
      closeDownloadPopup();
      const model = MODELS.find((m) => m.key === key);
      if (model) addModel(model);
    });
    $("dlMtp").addEventListener("click", () => openDownloadPopup("gemma_mtp"));
    $("dlBrowser").addEventListener("click", (event) => {
      event.preventDefault();
      if (download) openDownload(download.url);
    });
    $("dlOverlay").addEventListener("click", (event) => {
      // Only dismiss from the confirm view — a stray click must never
      // interrupt a download that's running.
      if (event.target === $("dlOverlay") && $("dlProgressView").hidden) {
        closeDownloadPopup();
      }
    });

    $("newChatBtn").addEventListener("click", createConversation);
    $("composer").addEventListener("submit", sendMessage);
    $("stopBtn").addEventListener("click", stopGeneration);
    $("searchBtn").addEventListener("click", () => {
      const query = $("input").value.trim();
      if (query) performWebSearch(query);
      else toast("Type something to search for first.");
    });
    $("searchPanelClose").addEventListener("click", hideSearchPanel);
    wireChatView();
    wireMsgMenu();

    // Sidebar theme control: cycles light → dark → system, skipping any
    // step that would resolve to the theme already on screen (so the
    // first click from "system" always shows a visible change).
    const themeBtn = $("themeBtn");
    const THEME_LABELS = { light: "Light", dark: "Dark", system: "Match system" };
    const refreshThemeTitle = () => {
      themeBtn.title = "Theme: " + THEME_LABELS[window.JerryTheme.get()] + " — click to change";
      themeBtn.setAttribute("aria-label", themeBtn.title);
    };
    refreshThemeTitle();
    themeBtn.addEventListener("click", () => {
      const cycle = ["light", "dark", "system"];
      const current = window.JerryTheme.get();
      const now = document.documentElement.dataset.theme;
      const start = cycle.indexOf(current);
      let chosen = current;
      for (let step = 1; step <= cycle.length; step += 1) {
        const candidate = cycle[(start + step) % cycle.length];
        if (step === cycle.length || resolveTheme(candidate) !== now) {
          chosen = candidate;
          break;
        }
      }
      window.JerryTheme.set(chosen);
      refreshThemeTitle();
      toast("Theme: " + THEME_LABELS[chosen]);
    });

    $("input").addEventListener("input", (event) => {
      autosizeDebounced(event.target);
      setSendReady();
    });
    $("input").addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        $("composer").requestSubmit();
      }
    });

    $("sideToggle").addEventListener("click", () => {
      document.body.classList.toggle("side-hidden");
    });

    // Mode selector: Chat | Voice Agent (Stage 16).
    for (const button of document.querySelectorAll("#modeSwitch .mode-btn")) {
      button.addEventListener("click", () => setMode(button.dataset.mode));
    }
    syncModeSwitch();

    // The voice stage's controls. voice.js never invokes; app.js owns
    // every backend call and hands the handlers in here.
    if (window.JerryVoice) {
      window.JerryVoice.init({
        onTalk: voiceTalk,
        onStop: stopVoiceAgent,
        onNewVoiceChat: newVoiceChat,
        onDownloadStt: downloadSttAssets,
        onCancelStt: cancelSttDownload,
        onDownloadTts: downloadTtsAssets,
      });
    }

    // Narrow windows float the sidebar over the conversation, which puts
    // it on top of the toggle above. It closes from its own × instead,
    // or from a click on the scrim beside it. Only the scrim reports the
    // main element itself as the target — the topbar's own buttons are
    // children of #main, so they never land here.
    $("sideClose").addEventListener("click", () => {
      document.body.classList.add("side-hidden");
    });
    $("main").addEventListener("click", (event) => {
      if (!isNarrow() || document.body.classList.contains("side-hidden")) return;
      if (event.target !== $("main")) return;
      document.body.classList.add("side-hidden");
    });

    $("statsToggle").addEventListener("click", () => {
      setStatsVisible(!document.body.classList.contains("stats-on"));
    });
    $("statsClose").addEventListener("click", () => setStatsVisible(false));

    $("advBtn").addEventListener("click", openGeneral);
    $("sideSettingsBtn").addEventListener("click", openGeneral);
    $("genAdvancedOpen").addEventListener("click", () => {
      advancedFromGeneral = true;
      openAdvanced();
    });
    $("genDone").addEventListener("click", closeGeneral);
    $("genClose").addEventListener("click", closeGeneral);
    $("genOverlay").addEventListener("click", (event) => {
      if (event.target === $("genOverlay")) closeGeneral();
    });
    $("genMemoryOpen").addEventListener("click", () => {
      void openMemory();
    });
    $("memDone").addEventListener("click", closeMemory);
    $("memClose").addEventListener("click", closeMemory);
    $("memOverlay").addEventListener("click", (event) => {
      if (event.target === $("memOverlay")) closeMemory();
    });
    $("memSearch").addEventListener("input", () => {
      memQuery = $("memSearch").value;
      memClearForgetArm();
      renderMemories();
    });
    $("memShowSuperseded").addEventListener("change", () => {
      memShowSuperseded = $("memShowSuperseded").checked;
      syncSwitch($("memShowSuperseded"));
      renderMemories();
    });
    $("memAddForm").addEventListener("submit", (event) => {
      event.preventDefault();
      void (async () => {
        const text = $("memAddText").value;
        const tags = memParseTagsInput($("memAddTags").value);
        memClearError();
        try {
          await invoke("memory_add", { text, tags, supersedes: null });
          $("memAddText").value = "";
          $("memAddTags").value = "";
          await reloadMemories();
          toast("Memory added.");
        } catch (error) {
          memShowError(typeof error === "string" ? error : "Jerry couldn't add that memory.");
        }
      })();
    });
    $("memList").addEventListener("click", (event) => {
      const save = event.target.closest(".mem-edit-save");
      if (save) {
        void memSaveInlineEdit(save.closest(".mem-edit"));
        return;
      }
      const cancel = event.target.closest(".mem-edit-cancel");
      if (cancel) {
        cancel.closest(".mem-edit").hidden = true;
        memClearError();
        return;
      }
      const button = event.target.closest("[data-act]");
      if (!button) return;
      if (button.closest(".mem-edit")) return;
      void memHandleAction(button);
    });
    $("memPurge").addEventListener("click", () => {
      void (async () => {
        const button = $("memPurge");
        const superseded = memories.filter((entry) => entry.status === "superseded").length;
        if (!memPurgeArmed) {
          if (superseded === 0) {
            toast("No replaced memories to forget.");
            return;
          }
          memPurgeArmed = true;
          button.classList.add("is-confirming");
          button.textContent = `Click again to forget ${superseded} replaced ${superseded === 1 ? "memory" : "memories"}`;
          memPurgeTimer = setTimeout(memClearPurgeArm, 4000);
          return;
        }
        memClearPurgeArm();
        try {
          const forgotten = await invoke("memory_purge_superseded");
          await reloadMemories();
          toast(
            forgotten === 0
              ? "No replaced memories to forget."
              : `Forgot ${forgotten} replaced ${forgotten === 1 ? "memory" : "memories"}.`
          );
        } catch (error) {
          memShowError(
            typeof error === "string" ? error : "Jerry couldn't forget the replaced memories."
          );
        }
      })();
    });
    $("advReset").addEventListener("click", resetAdvanced);
    $("advDashBtn").addEventListener("click", openAdvancedDashboard);
    $("sideDashBtn").addEventListener("click", openAdvancedDashboard);
    $("dashClose").addEventListener("click", closeAdvancedDashboard);
    // The workspace is full-screen: there is no backdrop to click.
    for (const button of document.querySelectorAll("#genOverlay .gen-theme-seg button")) {
      button.addEventListener("click", () => {
        for (const other of document.querySelectorAll("#genOverlay .gen-theme-seg button")) {
          other.setAttribute("aria-checked", String(other === button));
        }
        window.JerryTheme.set(button.dataset.genTheme);
        const label =
          button.dataset.genTheme === "light"
            ? "Light"
            : button.dataset.genTheme === "dark"
              ? "Dark"
              : "Match system";
        toast("Theme: " + label);
      });
    }
    $("genStatsDefault").addEventListener("change", () => {
      syncSwitch($("genStatsDefault"));
      try {
        // "off" is the value storedStatsDefault() and boot() read back.
        localStorage.setItem(
          "jerry.statsDefault",
          $("genStatsDefault").checked ? "true" : "off"
        );
      } catch {
        /* preview-only storage; ignore failures */
      }
      saveUserSettings();
    });
    $("genWebSearch").addEventListener("change", () => {
      syncSwitch($("genWebSearch"));
      app.webSearchEnabled = $("genWebSearch").checked;
      updateSearchButtonVisibility();
      saveUserSettings();
    });
    $("genVoiceEnabled").addEventListener("change", async () => {
      app.voiceEnabled = $("genVoiceEnabled").checked;
      syncSwitch($("genVoiceEnabled"));
      saveVoiceSettings();
      updateVoiceUI();
      if (app.voiceEnabled) {
        // Trigger download if assets not present
        const status = await invoke("get_voice_assets_status").catch(() => ({ status: "missing" }));
        if (status.status !== "ready") {
          downloadVoiceAssets();
        }
      }
      toast(app.voiceEnabled ? "Voice enabled. Model will download if needed." : "Voice disabled.");
    });
    $("genVoiceAutoPlay").addEventListener("change", () => {
      app.voiceAutoPlay = $("genVoiceAutoPlay").checked;
      syncSwitch($("genVoiceAutoPlay"));
      saveVoiceSettings();
    });
    $("genVoiceVolume").addEventListener("input", () => {
      app.voiceVolume = parseFloat($("genVoiceVolume").value);
      $("genVoiceVolumeOut").textContent = `${Math.round(app.voiceVolume * 100)}%`;
    });
    $("genVoiceVolume").addEventListener("change", () => {
      saveVoiceSettings();
    });
    for (const button of document.querySelectorAll("#genOverlay [data-voice]")) {
      button.addEventListener("click", () => {
        for (const other of document.querySelectorAll("#genOverlay [data-voice]")) {
          other.setAttribute("aria-checked", String(other === button));
        }
        app.voiceDefaultVoice = button.dataset.voice;
        saveVoiceSettings();
        toast(`Default voice: ${button.dataset.voice === "builtin" ? "Built-in" : "JerryV2"}`);
      });
    }
    $("genVoiceDownload").addEventListener("click", () => {
      downloadVoiceAssets();
    });
    // Ambient animation: the toggle attaches/tears down the canvas,
    // the intensity segment retunes a live animation in place.
    $("genAmbientEnabled").addEventListener("change", () => {
      syncSwitch($("genAmbientEnabled"));
      setAmbientEnabled($("genAmbientEnabled").checked);
      saveUserSettings();
    });
    for (const button of document.querySelectorAll("#genOverlay [data-ambient]")) {
      button.addEventListener("click", () => {
        if (button.disabled) return;
        for (const other of document.querySelectorAll("#genOverlay [data-ambient]")) {
          other.setAttribute("aria-checked", String(other === button));
        }
        app.ambientIntensity = button.dataset.ambient;
        if (app.ambient) app.ambient.setIntensity(app.ambientIntensity);
        saveUserSettings();
      });
    }
    for (const button of document.querySelectorAll("#genOverlay [data-searchmax]")) {
      button.addEventListener("click", () => {
        if (button.disabled) return;
        for (const other of document.querySelectorAll("#genOverlay [data-searchmax]")) {
          other.setAttribute("aria-checked", String(other === button));
        }
        app.searchMax = Number(button.dataset.searchmax);
        saveUserSettings();
      });
    }
    for (const button of document.querySelectorAll("#genOverlay [data-searchpanelsecs]")) {
      button.addEventListener("click", () => {
        if (button.disabled) return;
        for (const other of document.querySelectorAll("#genOverlay [data-searchpanelsecs]")) {
          other.setAttribute("aria-checked", String(other === button));
        }
        app.searchPanelSecs = Number(button.dataset.searchpanelsecs);
        if (window.JerryVoice) window.JerryVoice.setSearchPanelSecs(app.searchPanelSecs);
        saveUserSettings();
      });
    }

    // Welcome tour controls (Stage 14)
    $("genWelcomeEnabled").addEventListener("change", () => {
      app.welcomeTourEnabled = $("genWelcomeEnabled").checked;
      syncSwitch($("genWelcomeEnabled"));
      saveUserSettings();
      toast(app.welcomeTourEnabled ? "Welcome tour enabled." : "Welcome tour disabled.");
    });
    for (const button of document.querySelectorAll("#genOverlay [data-welcome]")) {
      button.addEventListener("click", () => {
        for (const other of document.querySelectorAll("#genOverlay [data-welcome]")) {
          other.setAttribute("aria-checked", String(other === button));
        }
        app.welcomePersonality = button.dataset.welcome;
        saveUserSettings();
        toast(`Welcome personality: ${button.dataset.welcome.charAt(0).toUpperCase() + button.dataset.welcome.slice(1)}`);
      });
    }
    $("genWelcomeReplay").addEventListener("click", async () => {
      // Leave Settings first: it is a full-screen overlay of its own, so
      // the tour would otherwise open underneath it.
      closeGeneral();
      try {
        await runWelcomeTour();
      } catch (error) {
        console.warn("Welcome tour:", error);
        toast("Jerry couldn't start the welcome tour.");
      }
    });

    $("genAudioDevice").addEventListener("change", async () => {
      const select = $("genAudioDevice");
      app.voiceSink = select.value || "";
      try {
        const ctx = ensureAudioContext();
        if (typeof ctx.setSinkId === "function") await ctx.setSinkId(app.voiceSink);
      } catch {
        /* the browser refused the device — the system default stays */
      }
      saveUserSettings();
    });
    // Two-step confirm: one click arms it (label + class), a second
    // click inside the window resets; a lone click reverts on its own.
    let genResetTimer = null;
    $("genReset").addEventListener("click", () => {
      const button = $("genReset");
      if (!button.classList.contains("is-confirming")) {
        button.classList.add("is-confirming");
        button.textContent = "Click again to reset";
        genResetTimer = setTimeout(() => {
          button.classList.remove("is-confirming");
          button.textContent = "Reset settings to defaults";
        }, 4000);
        return;
      }
      clearTimeout(genResetTimer);
      genResetTimer = null;
      button.classList.remove("is-confirming");
      button.textContent = "Reset settings to defaults";
      resetUserSettings();
    });
    $("advDone").addEventListener("click", closeAdvanced);
    $("advClose").addEventListener("click", closeAdvanced);
    $("advOverlay").addEventListener("click", (event) => {
      if (event.target === $("advOverlay")) closeAdvanced();
    });
    for (const button of document.querySelectorAll("#advOverlay .seg button")) {
      button.addEventListener("click", () => {
        for (const other of document.querySelectorAll("#advOverlay .seg button")) {
          other.setAttribute("aria-checked", String(other === button));
        }
        saveAdvanced();
      });
    }
    $("advCtx").addEventListener("input", () => {
      $("advCtxOut").textContent = formatTokens($("advCtx").value);
    });
    $("advCtx").addEventListener("change", saveAdvanced);
    $("advCondense").addEventListener("input", () => {
      $("advCondenseOut").textContent = formatTokens($("advCondense").value);
    });
    $("advCondense").addEventListener("change", saveAdvanced);

    $("conversationsBtn").addEventListener("click", createConversation);

    $("modelChip").addEventListener("click", (event) => {
      event.stopPropagation();
      togglePopover();
    });

    window.addEventListener("resize", () => {
      if (!$("popover").hidden) positionPopover();
    });

    $("popover").addEventListener("click", (event) => {
      const button = event.target.closest('button[role="menuitemradio"]');
      if (!button) return;
      const key = button.getAttribute("data-model");
      const model = MODELS.find((m) => m.key === key);
      if (!model) return;
      if (!modelIsConfigured(model)) {
        openDownloadPopup(model.key);
        return;
      }
      app.selectedModel = key;
      localStorage.setItem("jerry.model", app.selectedModel);
      updateModelChip();
      closePopover();
      // Menu activation returns focus to the menu button, so the next
      // Tab continues from the chip instead of restarting at <body>.
      $("modelChip").focus();
    });

    document.addEventListener("click", (event) => {
      const chip = $("modelChip");
      const popover = $("popover");
      if (!chip.contains(event.target) && !popover.contains(event.target)) {
        closePopover();
      }
    });

    document.addEventListener("keydown", async (event) => {
      // First: the passcode gate and the setup wizard are modals too, and
      // they are exactly the moments when Tab must not escape. This runs
      // before the locked/wizard guards below for that reason.
      if (event.key === "Tab" && trapTabInModal(event)) return;

      if (event.ctrlKey && event.shiftKey && event.altKey && event.key.toLowerCase() === "d") {
        event.preventDefault();
        const panel = $("devPanel");
        panel.hidden = !panel.hidden;
        if (!panel.hidden) await renderDevPanel();
        return;
      }
      if (document.body.classList.contains("locked")) return;
      if ($("wizard").hidden === false) return;
      if (event.key === "Escape") {
        // Esc unwinds from the topmost surface down: floating menus
        // first (they sit above everything), then the inline delete
        // confirmation, then the dialogs — and never mid-download.
        if (app.searchPanelOpen) {
          hideSearchPanel();
        } else if (!$("msgMenu").hidden) {
          // Escape returns focus to the "more" button that opened it.
          const opener = msgMenuOpener;
          closeMsgMenu();
          if (opener && opener.isConnected) opener.focus();
        } else if (!$("popover").hidden && !$("popover").classList.contains("closing")) {
          // "closing" excluded: opening a dialog from a popover item
          // (the download popup) starts the popover's 150ms fade-out
          // first, and Esc during that window belongs to the dialog.
          closePopover();
          $("modelChip").focus();
        } else if (app.pendingDelete) {
          cancelPendingDelete();
        } else if (!$("dashOverlay").hidden) {
          closeAdvancedDashboard();
        } else if (!$("genOverlay").hidden) {
          closeGeneral();
        } else if (!$("memOverlay").hidden) {
          closeMemory();
        } else if (!$("advOverlay").hidden) {
          closeAdvanced();
        } else if (!$("dlOverlay").hidden && $("dlProgressView").hidden) {
          closeDownloadPopup();
        } else if (app.mode === "voice" && voiceAgent.running && window.JerryVoice) {
          // Escape interrupts Jerry: mid-speech/mid-thought → cut the
          // speech and listen again; already listening → step back to
          // standby; waiting on the wake word → turn the agent off.
          // (Only reached when no menu/dialog is open above it — the
          // branches above keep priority.)
          const vp = window.JerryVoice.getPhase();
          if (vp === "standby") {
            stopVoiceAgent();
          } else if (["speaking", "thinking", "searching", "listening"].includes(vp)) {
            invoke("voice_agent_interrupt").catch(() => {});
          }
        }
        return;
      }
      if (event.ctrlKey && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "n") {
        event.preventDefault();
        createConversation();
      }
      // Ctrl+, opens Settings (designsystem.md §15). The comma needs its
      // own check because e.key is "," on this combo, not a letter.
      if (event.ctrlKey && !event.shiftKey && !event.altKey && event.key === ",") {
        event.preventDefault();
        if ($("genOverlay").hidden && $("memOverlay").hidden) openGeneral();
      }
      if (event.ctrlKey && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "b") {
        event.preventDefault();
        document.body.classList.toggle("side-hidden");
      }
    });

    // Crossing below the narrow breakpoint collapses both panels so they
    // stop covering the conversation. Crossing back up leaves them as the
    // user left them — this is not a preference, just damage control.
    let wasNarrow = isNarrow();
    window.addEventListener("resize", () => {
      const narrow = isNarrow();
      if (narrow === wasNarrow) return;
      wasNarrow = narrow;
      if (narrow) applyNarrowDefaults();
    });
  }

  async function boot() {
    // The saved mode is read before anything else: the gate, the first
    // paint, and enterApp all need to know which screen is coming.
    app.mode = readStoredMode();
    wireEvents();
    attachSpectrum();
    // A window this narrow overlays both sidebars, so they start closed.
    // Set before the first await so nothing paints over the chat.
    applyNarrowDefaults();
    // The stats panel is on by default; respect an explicit opt-out.
    let storedStats = null;
    try {
      storedStats = localStorage.getItem("jerry.stats");
    } catch {
      storedStats = null;
    }
    if (storedStats === null) {
      // No explicit choice yet — honor the General settings default.
      try {
        storedStats = localStorage.getItem("jerry.statsDefault");
      } catch {
        storedStats = null;
      }
    }
    setStatsVisible(storedStats !== "off");
    // The stats default is applied above, so the narrow-window override
    // has to run after it to win.
    applyNarrowDefaults();
    // Load persisted settings (localStorage until the backend unlocks)
    await loadUserSettings();
    try {
      const state = await invoke("get_app_state");
      showGate(state.first_run ? "create" : "unlock");
    } catch (error) {
      showGate("unlock");
      showGateError("Jerry couldn't read its local files. Please restart the app.");
      console.error(error);
    }
  }

  // A crash inside boot() would otherwise be an invisible unhandled
  // rejection that leaves the user stuck on the pristine gate markup.
  document.addEventListener("DOMContentLoaded", () => {
    boot().catch((error) => {
      console.error("Jerry failed to start:", error);
      try {
        showGate("unlock");
        showGateError("Something went wrong while starting Jerry. Please restart the app.");
      } catch {
        /* the gate isn't ready — nothing more we can show */
      }
    });
  });

  /* ============================================================
     Browser mock backend — used only when not running in Tauri.
     Lets the UI flow be previewed and tested in a normal browser.
     ============================================================ */
  const Mock = (() => {
    const STORAGE_KEY = "jerry.mock.v1";
    const fnv = (text) => {
      let hash = 0x811c9dc5;
      for (let index = 0; index < text.length; index += 1) {
        hash ^= text.charCodeAt(index);
        hash = Math.imul(hash, 0x01000193) >>> 0;
      }
      return hash.toString(16);
    };
    let saved = null;
    try {
      saved = JSON.parse(localStorage.getItem(STORAGE_KEY) || "null");
    } catch {
      saved = null;
    }
    let firstRun = saved ? saved.firstRun : true;
    let config = saved ? saved.config : null;
    let passcodeHash = saved ? saved.passcodeHash : null;
    let counter = saved ? saved.counter : 0;
    const conversations = new Map(saved ? saved.conversations : []);
    // Preview-only mirror of the real memories.jr store: same entry shape,
    // same status lifecycle, persisted under the mock blob like everything
    // else here.
    const memories = Array.isArray(saved && saved.memories) ? saved.memories : [];

    const persist = () => {
      try {
        localStorage.setItem(
          STORAGE_KEY,
          JSON.stringify({
            firstRun,
            config,
            passcodeHash,
            counter,
            conversations: Array.from(conversations.entries()),
            memories,
          }),
        );
      } catch {
        /* preview-only storage; ignore failures */
      }
    };
    const now = () => Date.now();
    const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
    const clone = (value) => JSON.parse(JSON.stringify(value));

    function newConversation(title) {
      counter += 1;
      const conversation = {
        id: "conv-" + counter,
        title,
        messages: [],
        updated: now(),
      };
      conversations.set(conversation.id, conversation);
      return conversation;
    }

    function snapshot() {
      return {
        setup_complete: !!(config && config.setup_complete),
        models: (config && config.models) || {},
        conversations: Array.from(conversations.values())
          .map((c) => ({ id: c.id, title: c.title, updated: c.updated }))
          .sort((a, b) => b.updated - a.updated),
        llama_ready: true,
      };
    }

    /* ---- mock persistent memory (mirrors src-tauri/src/memory.rs) ---- */

    const MEMORY_TEXT_MAX = 4000;

    function memNormalizeText(raw) {
      const text = String(raw || "").trim();
      if (!text) throw "A memory can't be empty.";
      if ([...text].length > MEMORY_TEXT_MAX) {
        throw `That memory is too long — keep it under ${MEMORY_TEXT_MAX} characters.`;
      }
      return text;
    }

    function memNormalizeTags(tags) {
      const seen = new Set();
      const out = [];
      for (const raw of Array.isArray(tags) ? tags : []) {
        const collapsed = String(raw || "").split(/\s+/).filter(Boolean).join(" ");
        if (!collapsed) continue;
        const tag = [...collapsed.toLowerCase()].slice(0, 64).join("");
        if (seen.has(tag)) continue;
        seen.add(tag);
        out.push(tag);
        if (out.length === 16) break;
      }
      return out;
    }

    const memTokenRuns = (text) =>
      String(text || "").toLowerCase().split(/[^a-z0-9]+/).filter(Boolean);

    const memDuplicateKey = (text) => memTokenRuns(text).join(" ");

    function memScore(entry, terms) {
      if (!terms.length) return 0;
      const textTokens = memTokenRuns(entry.text);
      let score = 0;
      for (const term of terms) {
        const hits = textTokens.filter((token) => token === term).length;
        score += Math.min(hits, 3);
        if ((entry.tags || []).some((tag) => tag === term || tag.split(" ").includes(term))) {
          score += 2;
        }
      }
      return score;
    }

    const memStopWords = new Set([
      "the", "a", "an", "to", "of", "and", "or", "is", "are", "was", "were", "be", "been",
      "i", "me", "my", "you", "your", "it", "its", "that", "this", "for", "with", "on",
      "in", "at", "by", "from", "as", "do", "does", "did", "about", "what", "who",
    ]);

    const memTokenize = (query) =>
      String(query || "").toLowerCase().split(/[^a-z0-9]+/).filter((t) => t && !memStopWords.has(t));

    function memSortEntries(entries) {
      return [...entries].sort((a, b) => {
        const rank = (a.status === "active" ? 0 : 1) - (b.status === "active" ? 0 : 1);
        return rank !== 0 ? rank : b.updated_at_ms - a.updated_at_ms;
      });
    }

    function memListImpl() {
      const active = memories.filter((entry) => entry.status === "active").length;
      return {
        entries: memSortEntries(memories),
        active,
        superseded: memories.length - active,
      };
    }

    function memAddImpl(text, tags, supersedes) {
      const norm = memNormalizeText(text);
      const key = memDuplicateKey(norm);
      if (memories.some((entry) => entry.status === "active" && memDuplicateKey(entry.text) === key)) {
        throw "Jerry already remembers that.";
      }
      let old = null;
      if (supersedes) {
        old = memories.find((entry) => entry.id === supersedes);
        if (!old) throw "That memory could not be found.";
        if (old.status !== "active") throw "That memory was already replaced.";
      }
      counter += 1;
      const entry = {
        id: "mem-" + counter + "-" + Math.random().toString(16).slice(2, 8),
        text: norm,
        tags: memNormalizeTags(tags),
        created_at_ms: now(),
        updated_at_ms: now(),
        status: "active",
        superseded_by: null,
      };
      memories.push(entry);
      if (old) {
        old.status = "superseded";
        old.superseded_by = entry.id;
        old.updated_at_ms = now();
      }
      persist();
      return entry;
    }

    function memUpdateImpl(id, text, tags) {
      const norm = memNormalizeText(text);
      const key = memDuplicateKey(norm);
      const entry = memories.find((candidate) => candidate.id === id);
      if (!entry) throw "That memory could not be found.";
      if (entry.status !== "active") {
        throw "That memory was already replaced — edit the newer one instead.";
      }
      if (memories.some((candidate) => candidate.status === "active" && candidate.id !== id && memDuplicateKey(candidate.text) === key)) {
        throw "Jerry already remembers that.";
      }
      entry.text = norm;
      entry.tags = memNormalizeTags(tags);
      entry.updated_at_ms = now();
      persist();
      return entry;
    }

    function memDeleteImpl(id) {
      const index = memories.findIndex((entry) => entry.id === id);
      if (index === -1) throw "That memory is already gone.";
      memories.splice(index, 1);
      for (const entry of memories) {
        if (entry.superseded_by === id) entry.superseded_by = null;
      }
      persist();
      return null;
    }

    function memSearchImpl(query, limit) {
      const cap = Math.min(20, Math.max(1, Number(limit) || 3));
      const terms = memTokenize(query);
      return memories
        .filter((entry) => entry.status === "active")
        .map((entry) => ({ entry, score: memScore(entry, terms) }))
        .filter((hit) => hit.score >= 1)
        .sort((a, b) => (b.score - a.score) || (b.entry.updated_at_ms - a.entry.updated_at_ms))
        .slice(0, cap);
    }

    function memPurgeImpl() {
      const before = memories.length;
      for (let index = memories.length - 1; index >= 0; index -= 1) {
        if (memories[index].status === "superseded") memories.splice(index, 1);
      }
      const purged = before - memories.length;
      if (purged > 0) persist();
      return purged;
    }

    // ---- stats sidebar preview: a fake engine ticking into the UI ----
    let statsChannel = null;
    let statsTimer = null;
    let mockStarted = false;
    let mockUsed = 48;
    let mockPhase = null;
    let mockRead = 0;
    let mockStopped = false;
    const MOCK_CTX = 4096;

    // The engine's room follows the user's target setting — the real
    // backend starts the engine with that context (backing off only
    // when RAM is short, which the preview never is).
    function mockCtx() {
      const target = config && config.target_ctx;
      return typeof target === "number" && target > 0 ? target : MOCK_CTX;
    }

    // Shaped telemetry for the dashboard preview. The real app renders
    // only engine-measured records; this exists so every rendering path
    // (success, failure, sparse history) can be seen without Tauri.
    const telemetryRecords = [];
    function mockTelemetry() {
      return telemetryRecords.slice(-50);
    }
    function recordMockRequest(ok, error) {
      const now = Date.now();
      const duration = 1400 + Math.round(Math.random() * 2600);
      telemetryRecords.push({
        started_at_ms: now - duration,
        ttft_ms: 320 + Math.round(Math.random() * 700),
        duration_ms: duration,
        ok,
        error: ok ? null : error || "The model engine stopped responding.",
        reply_chars: ok ? 240 + Math.round(Math.random() * 600) : 0,
        prompt_tokens: 300 + Math.round(Math.random() * 400),
        generated_tokens: ok ? 90 + Math.round(Math.random() * 260) : 0,
      });
      if (telemetryRecords.length > 50) telemetryRecords.shift();
    }

    // ---- Voice Agent preview (Stage 16): a scripted stand-in agent ----
    const mockVoice = {
      running: false,
      stt: true, // the preview pretends the one-time downloads happened
      channel: null,
      timers: [],
      sttCancelled: false,
    };
    function mockVoiceStatus() {
      return {
        stt_ready: mockVoice.stt,
        stt_language: "en",
        inactivity_secs: 12,
        threshold: 0.5,
        voice_ready: true,
        mic_available: true,
        running: mockVoice.running,
      };
    }
    function mockVoiceClear() {
      for (const timer of mockVoice.timers) clearTimeout(timer);
      mockVoice.timers = [];
    }
    function mockVoiceStart(channel) {
      mockVoiceClear();
      mockVoice.running = true;
      mockVoice.channel = channel || null;
      mockVoiceLap();
    }
    function mockVoiceStop() {
      mockVoiceClear();
      mockVoice.running = false;
      mockVoice.channel = null;
    }
    // One demo turn: wake → partials → final → thinking → reasoning →
    // search → answer streaming (with loudness ticks for the orb) →
    // follow-up listening. Timed so every stage rendering path gets seen.
    function mockVoiceLap() {
      const send = (event) => {
        if (mockVoice.channel && typeof mockVoice.channel.onmessage === "function") {
          mockVoice.channel.onmessage(event);
        }
      };
      let t = 0;
      const at = (delay, fn) => {
        t += delay;
        mockVoice.timers.push(
          setTimeout(() => {
            if (mockVoice.running) fn();
          }, t)
        );
      };
      // Token-ish chunks for the generation view — the mock streams in
      // small pieces, like the real engine does.
      const sendGeneration = (text, reasoning) => {
        const words = text.split(" ");
        let buf = "";
        for (const w of words) {
          buf += (buf ? " " : "") + w;
          if (buf.length >= 14) {
            send({ event: "generation", text: buf, reasoning });
            buf = "";
          }
        }
        if (buf) send({ event: "generation", text: buf, reasoning });
      };
      at(50, () => send({ event: "wake_detected", score: 0.87 }));
      at(0, () => send({ event: "state", state: "listening" }));
      at(400, () => send({ event: "partial_transcript", text: "hey jerry what's" }));
      at(500, () => send({ event: "partial_transcript", text: "hey jerry what's the weather" }));
      at(700, () =>
        send({ event: "final_transcript", text: "Hey Jerry, what's the weather like today?" })
      );
      at(500, () => send({ event: "state", state: "thinking" }));
      at(300, () =>
        sendGeneration("Let me think about that. Checking the current weather…", true)
      );
      at(1100, () => send({ event: "searching", query: "weather today" }));
      // The full search-pane sequence, so the split view previews
      // offline: results → the exact text sent to Jerry → the pick →
      // the page (embed-refused, so the fallback text shows without a
      // network) → the condense conversation thinking + writing → the
      // final answer merging in over it.
      at(600, () =>
        send({
          event: "search_results",
          query: "weather today",
          results: [
            {
              index: 1,
              title: "Berlin weather today",
              url: "https://example.com/berlin-weather",
              snippet: "Sunny intervals, high of 8°C, light wind.",
            },
            {
              index: 2,
              title: "Weekend forecast Berlin",
              url: "https://example.com/berlin-weekend",
              snippet: "Rain moving in tomorrow afternoon.",
            },
          ],
        })
      );
      at(300, () =>
        send({
          event: "search_info",
          text:
            'Results for "weather today":\n' +
            "[1] Berlin weather today | Sunny intervals, high of 8°C, light wind. | https://example.com/berlin-weather\n" +
            "[2] Weekend forecast Berlin | Rain moving in tomorrow afternoon. | https://example.com/berlin-weekend\n" +
            "Call read with result numbers for full pages, or answer directly if snippets suffice.",
        })
      );
      // Round 2 of the tool loop: the model reasons about WHICH page
      // to read. The pane holds it (split shape), then drops it —
      // search_picked below proves it was a tool round's thinking,
      // never the answer's.
      at(300, () => sendGeneration("I should read the first result.", true));
      at(600, () => send({ event: "search_picked", indices: [1] }));
      at(500, () =>
        send({
          event: "search_page",
          index: 1,
          title: "Berlin weather today",
          url: "https://example.com/berlin-weather",
          text: "Berlin weather today: sunny intervals throughout the day. High of 8°C around midday, falling to 3°C tonight. Light northerly wind, humidity near 60%.",
          embed_refused: true,
        })
      );
      // The condense conversation thinks first (reasoning: true), then
      // writes its notes — the lower half's second generation panel.
      at(700, () =>
        send({
          event: "search_condensing",
          text: "The page gives current conditions and the day's forecast.",
          reasoning: true,
        })
      );
      at(350, () => send({ event: "search_condensing", text: "Berlin today: sunny intervals, " }));
      at(250, () => send({ event: "search_condensing", text: "high 8°C midday, 3°C tonight, light northerly wind." }));
      at(400, () =>
        send({
          event: "search_notes",
          text: "Berlin today: sunny intervals throughout. High 8°C around midday, falling to 3°C tonight. Light northerly wind, humidity near 60%.",
        })
      );
      // The final stream begins — its answer streams in the CENTER
      // Generation panel only (the right pane already merged into the
      // exact notes and runs its own countdown). The first sentence
      // starts speech mid-stream; reply_done ends the turn.
      at(600, () => {
        sendGeneration("Sunny intervals, high near 8.", true);
        sendGeneration("It's a bright, crisp day —", false);
        send({ event: "reply", text: "It's a bright, crisp day —" });
        send({ event: "state", state: "speaking" });
      });
      for (let i = 0; i < 16; i++) {
        at(60, () => send({ event: "rms", value: 0.2 + Math.random() * 0.5 }));
      }
      at(700, () => {
        sendGeneration("about eight degrees and sunny.", false);
        send({ event: "reply", text: "about eight degrees and sunny." });
      });
      at(400, () => send({ event: "reply_done" }));
      at(1800, () => send({ event: "state", state: "listening" }));
    }

    function tickStats() {
      if (!statsChannel || !statsChannel.onmessage) return;
      const reading = stats.phase === "reading";
      const writing = stats.phase === "writing";
      // Any reply activity means "the engine is up" — the first send
      // flips this before a writing tick ever happens.
      if (reading || writing) mockStarted = true;
      if ((reading || writing) && !mockPhase) mockRead = 0; // fresh reply
      if (reading) mockRead = Math.min(320, mockRead + 46);
      if (writing) mockUsed = Math.min(mockCtx() - 240, mockUsed + 11);
      mockPhase = stats.phase;
      statsChannel.onmessage({
        running: mockStarted,
        ctx: mockCtx(),
        used: mockStarted ? mockUsed : 0,
        processing: reading || writing,
        prefill_done: reading ? mockRead : writing ? 320 : 0,
        prefill_total: reading || writing ? 320 : 0,
        gen_tps: writing ? 36 + Math.random() * 7 : null,
        prompt_tps: reading ? 138 + Math.random() * 22 : null,
      });
    }

    return {
      async invoke(command, args = {}) {
        switch (command) {
          case "get_app_state":
            return {
              first_run: firstRun,
              setup_complete: !!(config && config.setup_complete),
              models: (config && config.models) || {},
              llama_ready: true,
            };
          case "create_passcode":
            firstRun = false;
            config = { models: {} };
            passcodeHash = fnv(args.passcode || "");
            persist();
            return null;
          case "unlock_app":
            if (passcodeHash && fnv(args.passcode || "") !== passcodeHash) {
              throw "That passcode didn't work. Try again.";
            }
            return snapshot();
          case "get_free_space":
            // Plenty of room in the preview, so the happy path is the default.
            return 47_000_000_000;
          case "download_model": {
            // The real backend saves the finished file and points the config
            // at it while downloading; the preview records the same thing so
            // a reload still knows the model is there.
            const path = `/home/you/.local/share/com.jerryai.jerry/models/${args.model}.gguf`;
            if (args.model !== "gemma_mtp") {
              config = config || { models: {} };
              config.models[args.model] = path;
              persist();
            }
            return { status: "completed", path };
          }
          case "pick_model_file":
            await sleep(240);
            config = config || { models: {} };
            config.models[args.model] = `/home/you/models/${args.model}-Q4_K_M.gguf`;
            persist();
            return {
              name: args.model + "-Q4_K_M.gguf",
              path: config.models[args.model],
            };
          case "complete_setup":
            config = config || { models: {} };
            config.setup_complete = true;
            if (conversations.size === 0) {
              const conversation = newConversation("Welcome to Jerry");
              conversation.messages.push({
                role: "assistant",
                content:
                  "Hi, I'm Jerry. This conversation lives only on your computer, encrypted with your passcode. Once a model is connected, I'll be able to reply here.",
                ts: now(),
              });
            }
            persist();
            return snapshot();
          case "new_conversation": {
            const conversation = newConversation("New chat");
            persist();
            return clone(conversation);
          }
          case "append_message": {
            const conversation = conversations.get(args.id);
            if (!conversation) throw "Conversation not found.";
            if (conversation.title === "New chat" && args.role === "user") {
              conversation.title =
                args.content.length > 42
                  ? args.content.slice(0, 42) + "…"
                  : args.content;
            }
            conversation.messages.push({
              role: args.role,
              content: args.content,
              ts: now(),
            });
            // A completed assistant reply stands in for a finished
            // request, so the dashboard history grows as you chat.
            if (args.role === "assistant") recordMockRequest(true);
            conversation.updated = now();
            persist();
            return clone(conversation);
          }
          case "load_conversation": {
            const conversation = conversations.get(args.id);
            if (!conversation) throw "Conversation not found.";
            return clone(conversation);
          }
          case "delete_conversation": {
            if (!conversations.has(args.id)) {
              throw "That conversation couldn't be found.";
            }
            conversations.delete(args.id);
            persist();
            return null;
          }
          case "debug_info":
            return {
              data_dir: "(browser mock — not the real app)",
              setup_complete: !!(config && config.setup_complete),
              models: (config && config.models) || {},
              llama_path: null,
              conversation_files: conversations.size,
              unlocked: true,
            };
          case "ensure_engine":
            return "/mock/llama-server";
          case "engine_ready":
            return true;
          case "watch_stats": {
            statsChannel = args.channel || null;
            if (!statsTimer) statsTimer = setInterval(tickStats, 500);
            tickStats();
            return undefined;
          }
          case "memory_list":
            return memListImpl();
          case "memory_add":
            return memAddImpl(args.text, args.tags, args.supersedes || null);
          case "memory_update":
            return memUpdateImpl(args.id, args.text, args.tags);
          case "memory_delete":
            return memDeleteImpl(args.id);
          case "memory_supersede":
            return memAddImpl(args.newText, args.newTags, args.oldId);
          case "memory_search":
            return memSearchImpl(args.query, args.limit);
          case "memory_purge_superseded":
            return memPurgeImpl();
          case "get_advanced": {
            // Mirror the real backend: the first read computes and persists
            // a plausible RAM-derived target instead of leaving it null.
            if (config && !config.target_ctx) {
              config.target_ctx = 48828;
              persist();
            }
            return {
              kv_quant: (config && config.kv_quant) || "auto",
              target_ctx: (config && config.target_ctx) || null,
              condense_max_tokens: (config && config.condense_max_tokens) || 7000,
            };
          }
          case "save_advanced": {
            if (config) {
              config.kv_quant = args.kvQuant === "auto" ? null : args.kvQuant;
              config.target_ctx =
                typeof args.targetCtx === "number" ? args.targetCtx : null;
              if (typeof args.condenseMaxTokens === "number") {
                config.condense_max_tokens = Math.min(
                  18000,
                  Math.max(5000, args.condenseMaxTokens)
                );
              }
              persist();
            }
            return {
              kv_quant: (config && config.kv_quant) || "auto",
              target_ctx: (config && config.target_ctx) || null,
              condense_max_tokens: (config && config.condense_max_tokens) || 7000,
            };
          }
          case "reset_advanced": {
            // Mirror the real backend: the standing recommendation —
            // first-run sizing, held to the standing 20k-80k
            // preferences, with KV quality back to Auto.
            if (config) {
              config.kv_quant = null;
              config.target_ctx = 48828;
              config.condense_max_tokens = 7000;
            }
            persist();
            return {
              kv_quant: "auto",
              target_ctx: 48828,
              condense_max_tokens: 7000,
            };
          }
          case "get_settings": {
            // Same reader the preview uses everywhere else, so the
            // mock and the localStorage fallback always agree.
            return readStoredSettings();
          }
          case "save_settings": {
            // Mirror the real backend: sanitize (clamp) and hand back
            // the authoritative object.
            const saved = sanitizeSettings(args.settings);
            writeStoredSettings(saved);
            return saved;
          }
          case "stop_generation": {
            // The preview's typing loop notices this on its next tick.
            mockStopped = true;
            return null;
          }
          case "chat_reply": {
            // Preview: stream a canned reply through the channel
            const conversation = conversations.get(args.id);
            if (!conversation) throw "Conversation not found.";
            const reply = "This is a preview of Jerry's reply — it's typed out here so you can see the flow. Inside the app, a local model answers for real.";
            const channel = args.channel;
            mockStopped = false;
            // Also respect stopRequested from the frontend (exposed via window.__JERRY_STOP_REQUESTED)
            window.__JERRY_STOP_REQUESTED = false;
            if (channel && typeof channel.onmessage === "function") {
              let sent = 0;
              for (let upTo = 3; upTo <= reply.length + 2; upTo += 3) {
                if (mockStopped || window.__JERRY_STOP_REQUESTED) break;
                await new Promise((resolve) => setTimeout(resolve, 200));
                if (mockStopped || window.__JERRY_STOP_REQUESTED) break;
                const chunk = reply.slice(sent, upTo);
                sent = upTo;
                channel.onmessage(chunk);
              }
            }
            // Stopped: write nothing at all
            const content = (mockStopped || window.__JERRY_STOP_REQUESTED) ? null : reply;
            if (content) {
              conversation.messages.push({ role: "assistant", content, ts: now() });
              recordMockRequest(true);
              conversation.updated = now();
              persist();
            }
            return clone(conversation);
          }
          case "chat_reply_quiet": {
            // Preview: return a canned reply without streaming
            const conversation = conversations.get(args.id);
            if (!conversation) throw "Conversation not found.";
            const reply = "This is a preview of Jerry's reply — it's typed out here so you can see the flow. Inside the app, a local model answers for real.";
            conversation.messages.push({ role: "assistant", content: reply, ts: now() });
            recordMockRequest(true);
            conversation.updated = now();
            persist();
            return clone(conversation);
          }
          case "regenerate_reply": {
            const conversation = conversations.get(args.id);
            if (!conversation) throw "Conversation not found.";
            const idx = args.index;
            if (idx >= conversation.messages.length) {
              throw "That reply doesn't exist in this conversation.";
            }
            if (conversation.messages[idx].role !== "assistant") {
              throw "That message isn't a reply.";
            }
            if (idx + 1 !== conversation.messages.length) {
              throw "Only the latest reply can be regenerated.";
            }
            // The old reply stays exactly where it is until there is a
            // replacement for it — mirroring the real backend, so a
            // stopped or failed regenerate keeps the previous answer.
            const fresh =
              "Here is a fresh answer — the previous reply was dropped and the model ran again over the same conversation.";
            const channel = args.channel;
            let kept = "";
            mockStopped = false;
            if (channel && typeof channel.onmessage === "function") {
              // Incremental deltas, exactly what the real stream sends.
              // Slower in preview so tests can interact with the stop button.
              let sent = 0;
              for (let upTo = 3; upTo <= fresh.length + 2; upTo += 3) {
                if (mockStopped || window.__JERRY_STOP_REQUESTED) break;
                await new Promise((resolve) => setTimeout(resolve, 200));
                if (mockStopped || window.__JERRY_STOP_REQUESTED) break;
                const chunk = fresh.slice(sent, upTo);
                sent = upTo;
                kept += chunk;
                channel.onmessage(chunk);
              }
            }
            // Stopped: write nothing at all, so the previous reply stays.
            const content = mockStopped ? null : kept || fresh;
            if (content) {
              conversation.messages[idx] = { role: "assistant", content, ts: now() };
              recordMockRequest(true);
              conversation.updated = now();
              persist();
            }
            return clone(conversation);
          }
          case "get_telemetry": {
            // Preview only: a few shaped records so the dashboard's
            // real rendering paths can be exercised. The app itself
            // always shows numbers measured by the engine.
            return { records: mockTelemetry() };
          }
          case "check_update": {
            // Preview: pretend we're up to date (no update banner in preview)
            return { update_available: false, current_version: "0.1.0", latest_version: "0.1.0" };
          }
          case "search_web_cmd": {
            // Preview: return mock search results
            await sleep(800); // simulate network delay
            const query = args.query || "";
            const maxResults = Number(args.maxResults) > 0 ? Math.round(Number(args.maxResults)) : 8;
            const mockResults = [
                {
                  title: "DuckDuckGo - Privacy, simplified.",
                  url: "https://duckduckgo.com/",
                  snippet: "The Internet privacy company that empowers you to seamlessly take control of your personal information online, without any tradeoffs.",
                  source: "DuckDuckGo"
                },
                {
                  title: "GitHub - Where the world builds software",
                  url: "https://github.com/",
                  snippet: "GitHub is where over 100 million developers shape the future of software, together. Contribute to open source projects, manage repositories, and collaborate.",
                  source: "Bing"
                },
                {
                  title: "MDN Web Docs - Web technology reference",
                  url: "https://developer.mozilla.org/",
                  snippet: "Resources for developers, by developers. MDN provides comprehensive documentation for HTML, CSS, JavaScript, and Web APIs.",
                  source: "Google"
                }
            ];
            return {
              query,
              results: mockResults.slice(0, maxResults),
              engine_used: "DuckDuckGo",
              timestamp: Date.now()
            };
          }
          case "open_external_link": {
            // Preview: open in a real browser tab. The native app hands
            // the URL to the OS, which uses the default browser.
            window.open(args.url, "_blank", "noopener,noreferrer");
            return null;
          }
          case "fetch_page_text": {
            // Preview: a stand-in page so the pick-a-result flow can be
            // seen end to end without a backend.
            return {
              url: args.url,
              title: "Sample page (browser preview)",
              text:
                "This is sample page text standing in for the real page.\n\n" +
                "In the shipped app Jerry opens the address you picked, reads " +
                "the whole page, and answers from what it actually says — the " +
                "title and snippet alone never reach the model.",
              truncated: false,
            };
          }
          case "get_voice_assets_status": {
            // Preview: pretend voice assets are ready
            return { status: "ready" };
          }
          case "synthesize_voice": {
            // Preview: return a silent audio buffer
            const duration = 0.5; // seconds
            const sampleRate = 24000;
            const samples = new Float32Array(Math.floor(sampleRate * duration)).fill(0);
            return { samples: Array.from(samples), sample_rate: sampleRate, channels: 1 };
          }
          case "download_voice_assets": {
            // Preview: simulate download with progress
            if (args.channel && typeof args.channel.onmessage === "function") {
              const total = 66_500_000; // ~64.5 MB model + ~2 MB voice
              const ticks = 10;
              for (let i = 1; i <= ticks; i++) {
                await new Promise((resolve) => setTimeout(resolve, 120));
                args.channel.onmessage({ received: Math.round((total * i) / ticks), total });
              }
            }
            return { status: "ready" };
          }
          case "cancel_voice_download": {
            // Preview: no-op
            return null;
          }

          /* ---- Voice Agent preview (Stage 16) ----
             A scripted stand-in for the backend agent: the same events
             the real runner emits, on timers, so the whole stage can be
             seen without a microphone, a model, or a speaker. */
          case "get_voice_agent_status":
            return mockVoiceStatus();
          case "start_voice_agent": {
            await sleep(200);
            mockVoiceStart(args.channel);
            return null;
          }
          case "stop_voice_agent":
            mockVoiceStop();
            return null;
          case "voice_agent_interrupt":
            // Preview: an interrupted turn drops straight back to
            // listening, like the real barge-in.
            mockVoiceClear();
            if (mockVoice.channel && typeof mockVoice.channel.onmessage === "function") {
              mockVoice.channel.onmessage({ event: "state", state: "listening" });
            }
            return null;
          case "voice_agent_talk":
            if (!mockVoice.running) {
              mockVoiceStart(mockVoice.channel);
            } else {
              mockVoiceClear();
              mockVoiceLap();
            }
            return null;
          case "ensure_stt_assets": {
            const total = 35_000_000; // the real pack + VAD, rounded
            const ticks = 10;
            mockVoice.sttCancelled = false;
            for (let i = 1; i <= ticks; i++) {
              await sleep(120);
              if (mockVoice.sttCancelled) throw "Download cancelled.";
              if (args.channel && typeof args.channel.onmessage === "function") {
                args.channel.onmessage({ received: Math.round((total * i) / ticks), total });
              }
            }
            mockVoice.stt = true;
            return null;
          }
          case "cancel_stt_download":
            mockVoice.sttCancelled = true;
            return null;
          case "set_voice_agent_config":
            return mockVoiceStatus();
          case "reset_voice_conversation":
            return null;

          default:
            throw "Unknown mock command: " + command;
        }
      },
    };
  })();
})();
