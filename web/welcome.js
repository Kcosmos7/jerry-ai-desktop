/* Jerry AI Desktop — Welcome Tour (Stage 14: Butler Welcome Experience)
 *
 * A one-time guided tour with Jerry the butler. app.js calls this
 * after the app has unlocked and rendered — from finishSetup on a fresh
 * install, and from Settings → Replay — so every spotlight lands on
 * live, interactive UI rather than on a screen that is still `inert`.
 *
 * This is a classic script that publishes itself on `window`; it has no
 * ES exports, so `import()` yields an empty namespace and destructuring
 * `startWelcomeTour` out of it gives `undefined`. app.js reads
 * `window.startWelcomeTour` directly for exactly that reason.
 *
 * TTS goes through the existing app.synthesizeAndPlay, ambient sync
 * through the existing state machine.
 */
(() => {
  "use strict";

  // ============================================================
  // Script variants — keyed by personality
  // ============================================================
  const SCRIPTS = {
    formal: [
      "Good evening. Welcome. I am Jerry.",
      "Allow me to give you a quick tour.",
      "In the left sidebar lie your conversations. Which are encrypted in real time with your password.",
      "This is the center console, where you may interact with me.",
      "In the right sidebar you may glimpse the AI engine stats. It is unlikely for the everyday user to need this though.",
      "Up here is the settings and stats toolbar for advanced customization.",
      "If my voice bothers you, you may silence me in settings.",
      "Welcome to Jerry AI 0.1, you're cleared to proceed."
    ],
    warm: [
      "Good evening! Welcome — I'm Jerry, your personal assistant.",
      "Let me show you around — it'll just take a moment.",
      "On your left are your conversations. Completely private, protected by your passcode.",
      "Here in the middle is where we'll chat. I'll listen, think, and reply.",
      "On the right you'll see how I'm doing — speed, memory, that sort of thing.",
      "Up top are your tools: web search, settings, and a few shortcuts.",
      "If you'd rather I stay quiet, you can turn my voice off in Settings. No hard feelings.",
      "So then — how can I help you today?"
    ],
    concise: [
      "Hello. I'm Jerry.",
      "Quick tour — eight steps.",
      "Left: your encrypted conversations.",
      "Center: our chat. You speak, I think, I reply.",
      "Right: live stats — speed and memory.",
      "Top bar: search, settings, shortcuts.",
      "Voice can be disabled in Settings.",
      "Ready when you are."
    ]
  };

  // One entry per script line — the indices have to line up with
  // SCRIPTS above. The first two lines are Jerry's greeting and his
  // promise of a tour, so there is nothing to point at yet; the last is
  // the sign-off. Every personality follows the same shape (greeting →
  // left → center → right → top → Settings → sign-off), so this single
  // table serves all three.
  const SPOTLIGHT_TARGETS = [
    { selector: null },                                            // 0  "Good evening. Welcome. I am Jerry."
    { selector: null },                                            // 1  "Allow me to give you a quick tour."
    { selector: "#sidebar", label: "Your conversations" },         // 2  "In the left sidebar..."
    { selector: "#chatScroller", label: "Our chat" },              // 3  "the center console"
    { selector: "#stats", label: "AI engine stats" },              // 4  "In the right sidebar..."
    { selector: ".topbar", label: "Settings and stats toolbar" },  // 5  "Up here is the settings and stats toolbar"
    { selector: "#advBtn", label: "Settings" },                    // 6  "silence me in settings"
    { selector: null }                                             // 7  "Welcome to Jerry AI 0.1..."
  ];

  const prefersReducedMotion = () =>
    window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  // Only one tour at a time — Settings → Replay can be double-clicked.
  let running = false;

  // ============================================================
  // Spotlight
  // ============================================================
  const spotlightEl = () => document.getElementById("welcomeSpotlight");

  // A closed hole: the veil covers the window with nothing punched out.
  // Used for the steps that have nothing to point at, and as the resting
  // state between two targets. The radii bottom out at 1px rather than
  // 0 — a zero-sized ellipse is a degenerate gradient some engines drop
  // outright, which would remove the mask and leave no hole at all.
  function veilOnly() {
    const el = spotlightEl();
    if (!el) return;
    el.style.setProperty("--spot-rx", "1px");
    el.style.setProperty("--spot-ry", "1px");
    el.hidden = false;
  }

  function openSpotlight(selector) {
    const el = spotlightEl();
    if (!el) return false;
    const target = selector ? document.querySelector(selector) : null;
    // A target that is not rendered (still collapsed, or simply absent)
    // would aim the hole at empty space — fall back to the plain veil
    // rather than highlighting nothing.
    if (!target) { veilOnly(); return false; }

    const rect = target.getBoundingClientRect();
    if (!rect.width || !rect.height) { veilOnly(); return false; }

    // An ellipse sized to the element, not a circle sized to its
    // diagonal: a circle big enough to cover a full-width element also
    // covered the rest of the window, so nothing read as highlighted.
    // A 96px floor keeps a 30px control (the Settings gear) from
    // producing a hole too small to notice.
    el.style.setProperty("--spot-x", `${rect.left + rect.width / 2}px`);
    el.style.setProperty("--spot-y", `${rect.top + rect.height / 2}px`);
    el.style.setProperty("--spot-rx", `${Math.max(rect.width, 96) / 2 + 40}px`);
    el.style.setProperty("--spot-ry", `${Math.max(rect.height, 96) / 2 + 40}px`);
    el.hidden = false;
    return true;
  }

  // Close the hole before moving on. Deliberately time-based rather than
  // waiting on `transitionend`: the radii animate masked custom
  // properties, and a tour must never hang on an event that may not fire.
  async function closeSpotlight(state) {
    const el = spotlightEl();
    if (!el || !state.holeOpen) return;
    state.holeOpen = false;
    el.style.setProperty("--spot-rx", "1px");
    el.style.setProperty("--spot-ry", "1px");
    if (!prefersReducedMotion()) await wait(300);
  }

  // ============================================================
  // Focus trap
  // ============================================================
  function trapFocus(card) {
    const focusable = card.querySelectorAll(
      'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
    );
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    if (!first || !last) return () => {};

    function handleTab(event) {
      if (event.key !== "Tab") return;
      // Focus can start on the card itself (it carries tabindex="-1" so
      // it can be focused programmatically). From there the browser's
      // default would walk *out* of the dialog, so pull it back in.
      if (!card.contains(document.activeElement)) {
        event.preventDefault();
        (event.shiftKey ? last : first).focus();
        return;
      }
      if (event.shiftKey) {
        if (document.activeElement === first) {
          event.preventDefault();
          last.focus();
        }
      } else if (document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    }

    card.addEventListener("keydown", handleTab);
    return () => card.removeEventListener("keydown", handleTab);
  }

  // ============================================================
  // Main entry point
  // ============================================================
  async function startWelcomeTour(app) {
    const overlay = document.getElementById("welcomeOverlay");
    const card = overlay && overlay.querySelector(".welcome-card");
    const titleEl = document.getElementById("welcomeTitle");
    const subEl = document.getElementById("welcomeSub");
    const stepNumEl = document.getElementById("welcomeStepNum");
    const totalEl = document.getElementById("welcomeTotal");
    const nextBtn = document.getElementById("welcomeNext");
    const skipBtn = document.getElementById("welcomeSkip");
    const skipAltBtn = document.getElementById("welcomeSkipAlt");

    const required = [overlay, card, titleEl, subEl, stepNumEl, totalEl, nextBtn, skipBtn, skipAltBtn];
    if (required.some((el) => !el)) {
      console.warn("Welcome tour: overlay is incomplete — skipping.");
      return { completed: false, skipped: true };
    }
    if (running) return { completed: false, skipped: true };
    running = true;

    const personality = app.welcomePersonality || "formal";
    const script = SCRIPTS[personality] || SCRIPTS.formal;
    const totalSteps = script.length;
    totalEl.textContent = String(totalSteps);

    // The formal personality gets Jerry's own voice; the other
    // flavours use the built-in one.
    const voiceId = personality === "formal" ? "jerryv2" : "builtin";

    // The tour speaks whether or not voice replies are switched on —
    // that is Jerry's whole job here. The fetch itself is started
    // once the greeting is on screen (see below) so a 65 MB download
    // never delays the tour card appearing.
    let voiceReady = false;
    let voicePromise = null;

    // Bumped whenever we move on early, so a line that is still being
    // synthesised never starts playing over the next one.
    let speakToken = 0;
    let advanceResolve = null;
    let nextListener = null;

    function advance(proceed) {
      const resolve = advanceResolve;
      advanceResolve = null;
      if (nextListener) {
        nextBtn.removeEventListener("click", nextListener);
        nextListener = null;
      }
      if (resolve) resolve(proceed);
    }

    // Resolves true on Next, false on Skip / the × / Escape. Arming it
    // before any waiting happens means a click is never swallowed while
    // the spotlight is mid-move.
    function waitForNext() {
      return new Promise((resolve) => {
        advanceResolve = resolve;
        nextListener = () => advance(!skipped);
        nextBtn.addEventListener("click", nextListener);
      });
    }

    let skipped = false;
    function requestSkip() {
      if (skipped) return;
      skipped = true;
      advance(false);
    }

    async function speak(line, index) {
      const token = speakToken;
      if (voicePromise) await voicePromise;
      if (token !== speakToken || !voiceReady) return;
      if (typeof app.synthesizeAndPlay !== "function") return;
      try {
        await app.synthesizeAndPlay(`welcome-${index}`, line, voiceId, {
          shouldAbort: () => token !== speakToken,
        });
      } catch (error) {
        console.warn(`Welcome TTS failed at step ${index}:`, error);
        // Text is already on screen — the tour carries on either way.
      }
    }

    function stopSpeaking() {
      speakToken += 1;
      if (typeof app.stopVoice === "function") {
        try { app.stopVoice(); } catch { /* nothing was playing */ }
      }
    }

    // The tour points at the side panels, which start collapsed on
    // narrow windows and (for stats) off by default. Open both for the
    // duration so every spotlight lands on something real, then put the
    // user's own arrangement back at the end. Only the live classes are
    // touched — the stored preference is never rewritten.
    const savedLayout = {
      sideHidden: document.body.classList.contains("side-hidden"),
      statsOn: document.body.classList.contains("stats-on"),
    };
    document.body.classList.add("touring");
    document.body.classList.remove("side-hidden");
    document.body.classList.add("stats-on");

    const untrap = trapFocus(card);
    const handleSkip = () => requestSkip();
    skipBtn.addEventListener("click", handleSkip);
    skipAltBtn.addEventListener("click", handleSkip);

    function handleEscape(event) {
      if (event.key === "Escape") requestSkip();
    }
    document.addEventListener("keydown", handleEscape);

    function cleanup() {
      skipBtn.removeEventListener("click", handleSkip);
      skipAltBtn.removeEventListener("click", handleSkip);
      document.removeEventListener("keydown", handleEscape);
      advance(null); // drop any pending Next listener
      untrap();
    }

    // Veil first, then reveal: the overlay is transparent, so showing it
    // before its veil would flash the bare app for a frame.
    veilOnly();
    overlay.hidden = false;
    card.focus();

    // Greeting is up — now fetch the voice in the background. Step 0's
    // speech awaits this, but the text and the Next button do not, so a
    // slow download costs nothing but silence.
    voicePromise = (async () => {
      if (typeof app.ensureVoiceAssets !== "function") return;
      try {
        const result = await app.ensureVoiceAssets();
        voiceReady = !!(result && result.ready);
      } catch (error) {
        console.warn("Welcome tour voice:", error);
      }
    })();

    const state = { holeOpen: false };
    const openSpot = (selector) => { state.holeOpen = openSpotlight(selector); };

    try {
      for (let i = 0; i < script.length; i++) {
        if (skipped) break;

        const line = script[i];
        const target = SPOTLIGHT_TARGETS[i] || { selector: null };

        titleEl.textContent = line;
        subEl.textContent = i < totalSteps - 1 ? "Click Next to continue" : "Click Next to finish";
        stepNumEl.textContent = String(i + 1);

        const proceed = waitForNext();
        const spoken = speak(line, i);

        await closeSpotlight(state);
        if (target.selector) openSpot(target.selector);

        const ok = await proceed;
        stopSpeaking();
        await spoken;
        if (!ok) break;
      }
    } finally {
      cleanup();
      stopSpeaking();

      const el = spotlightEl();
      if (el) {
        el.style.setProperty("--spot-rx", "1px");
        el.style.setProperty("--spot-ry", "1px");
        el.hidden = true;
      }
      overlay.hidden = true;

      // Restore the layout while `touring` still suppresses the slide,
      // so the panels snap back instead of animating behind a window
      // that is already gone.
      if (savedLayout.sideHidden) document.body.classList.add("side-hidden");
      document.body.classList.toggle("stats-on", savedLayout.statsOn);
      document.body.classList.remove("touring");

      const composer = document.getElementById("input");
      if (composer) composer.focus();

      running = false;
    }

    // Mark the tour as completed (or skipped) — either way it should
    // not ambush the user a second time.
    app.welcomeTourCompleted = true;
    app.welcomeTourVersion = 1;
    if (typeof app.saveUserSettings === "function") {
      await app.saveUserSettings();
    } else {
      try {
        localStorage.setItem("jerry.welcomeCompleted", "true");
        localStorage.setItem("jerry.welcomeVersion", "1");
        localStorage.setItem("jerry.welcomeEnabled", String(app.welcomeTourEnabled));
        localStorage.setItem("jerry.welcomePersonality", app.welcomePersonality || "formal");
      } catch {
        // Ignore — a preview without storage still gets its tour.
      }
    }

    return { completed: !skipped, skipped };
  }

  // Export — a classic script, so the only surface is `window`.
  window.startWelcomeTour = startWelcomeTour;
})();
