/* Jerry AI Desktop — Welcome Tour (Stage 14: Butler Welcome Experience)
 *
 * A one-time guided tour with Reginald the butler. Runs after first-run
 * setup completes and before the chat UI fully initializes. Uses the
 * existing synthesizeAndPlay for TTS, setAppState for ambient sync, and
 * the spotlight overlay defined in index.html.
 */
(() => {
  "use strict";

  // ============================================================
  // Script variants — keyed by personality
  // ============================================================
  const SCRIPTS = {
    formal: [
      "Good evening, sir. Welcome to Jerry. I am Reginald, your personal assistant.",
      "Allow me to give you the briefest of tours.",
      "To your left — your conversations. Utterly private, encrypted with your passcode.",
      "In the center — our dialogue. I shall speak when spoken to, and think when you ask.",
      "To your right — my vitals. Speed, memory, the machinery of thought.",
      "Above — the tools. Search the web. Adjust my mind. Summon me with a keystroke.",
      "And should you tire of my voice, simply silence me in Settings. I shan't take offence.",
      "Now then, sir. How may I be of service?"
    ],
    warm: [
      "Good evening! Welcome to Jerry. I'm Reginald, your personal assistant.",
      "Let me show you around — it'll just take a moment.",
      "On your left are your conversations. Completely private, protected by your passcode.",
      "Here in the middle is where we'll chat. I'll listen, think, and reply.",
      "On the right you'll see how I'm doing — speed, memory, that sort of thing.",
      "Up top are your tools: web search, settings, and a few shortcuts.",
      "If you'd rather I stay quiet, you can turn my voice off in Settings. No hard feelings.",
      "So then — how can I help you today?"
    ],
    concise: [
      "Welcome to Jerry. I'm Reginald.",
      "Quick tour — eight steps.",
      "Left: your encrypted conversations.",
      "Center: our chat. You speak, I think, I reply.",
      "Right: live stats — speed and memory.",
      "Top bar: search, settings, shortcuts.",
      "Voice can be disabled in Settings.",
      "Ready when you are."
    ]
  };

  // Spotlight targets for each step (0-indexed)
  const SPOTLIGHT_TARGETS = [
    { selector: "#sidebar", label: "Conversations" },
    { selector: "#chatScroller", label: "Chat area" },
    { selector: "#stats", label: "Performance sidebar" },
    { selector: ".topbar", label: "Top bar" },
    { selector: "#modelChip", label: "Model switcher" },
    { selector: ".voice-btn", label: "Voice controls" },
    { selector: null, label: null }, // Step 7 - no spotlight
    { selector: null, label: null }  // Step 8 - no spotlight
  ];

  // Reduced motion check
  const prefersReducedMotion = () =>
    window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  // Animate spotlight to target element
  function spotlight(selector, label) {
    const overlay = document.getElementById("welcomeSpotlight");
    if (!overlay) return Promise.resolve();

    if (!selector) {
      // Hide spotlight
      overlay.style.setProperty("--spot-r", "0px");
      overlay.hidden = true;
      return Promise.resolve();
    }

    const target = document.querySelector(selector);
    if (!target) {
      overlay.hidden = true;
      return Promise.resolve();
    }

    const rect = target.getBoundingClientRect();
    const centerX = rect.left + rect.width / 2;
    const centerY = rect.top + rect.height / 2;
    // Radius large enough to cover the element with comfortable padding
    const radius = Math.max(rect.width, rect.height) / 2 + 40;

    overlay.style.setProperty("--spot-x", `${centerX}px`);
    overlay.style.setProperty("--spot-y", `${centerY}px`);

    if (prefersReducedMotion()) {
      overlay.style.setProperty("--spot-r", `${radius}px`);
      overlay.hidden = false;
      return Promise.resolve();
    }

    // Animate radius from 0 to target
    overlay.style.setProperty("--spot-r", "0px");
    overlay.hidden = false;
    // Force reflow to trigger transition
    overlay.getBoundingClientRect();
    overlay.style.setProperty("--spot-r", `${radius}px`);

    return Promise.resolve();
  }

  // Hide spotlight with animation
  function hideSpotlight() {
    const overlay = document.getElementById("welcomeSpotlight");
    if (!overlay) return Promise.resolve();

    if (prefersReducedMotion()) {
      overlay.style.setProperty("--spot-r", "0px");
      overlay.hidden = true;
      return Promise.resolve();
    }

    overlay.style.setProperty("--spot-r", "0px");
    // Wait for transition to complete
    return new Promise((resolve) => {
      const handler = () => {
        overlay.removeEventListener("transitionend", handler);
        overlay.hidden = true;
        resolve();
      };
      overlay.addEventListener("transitionend", handler);
      // Fallback timeout
      setTimeout(resolve, 350);
    });
  }

  // Focus trap within the welcome card
  function trapFocus(card) {
    const focusable = card.querySelectorAll(
      'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
    );
    const first = focusable[0];
    const last = focusable[focusable.length - 1];

    function handleTab(event) {
      if (event.key !== "Tab") return;
      if (event.shiftKey) {
        if (document.activeElement === first) {
          event.preventDefault();
          last.focus();
        }
      } else {
        if (document.activeElement === last) {
          event.preventDefault();
          first.focus();
        }
      }
    }

    card.addEventListener("keydown", handleTab);
    return () => card.removeEventListener("keydown", handleTab);
  }

  // Main entry point
  async function startWelcomeTour(app) {
    const overlay = document.getElementById("welcomeOverlay");
    const card = overlay.querySelector(".welcome-card");
    const titleEl = document.getElementById("welcomeTitle");
    const subEl = document.getElementById("welcomeSub");
    const stepNumEl = document.getElementById("welcomeStepNum");
    const totalEl = document.getElementById("welcomeTotal");
    const nextBtn = document.getElementById("welcomeNext");
    const skipBtn = document.getElementById("welcomeSkip");
    const skipAltBtn = document.getElementById("welcomeSkipAlt");

    if (!overlay || !card) {
      console.warn("Welcome overlay elements not found");
      return { completed: false, skipped: true };
    }

    // Determine personality (default: formal)
    const personality = app.welcomePersonality || "formal";
    const script = SCRIPTS[personality] || SCRIPTS.formal;
    const totalSteps = script.length;
    totalEl.textContent = String(totalSteps);

    // Determine voice: JerryV2 for formal, builtin for others
    const voiceId = personality === "formal" ? "jerryv2" : "builtin";

    // Show overlay
    overlay.hidden = false;
    overlay.setAttribute("aria-modal", "true");
    card.focus();

    // Focus trap
    const untrap = trapFocus(card);

    // Track skip state
    let skipped = false;

    // Skip handler
    function handleSkip() {
      skipped = true;
    }

    skipBtn.addEventListener("click", handleSkip);
    skipAltBtn.addEventListener("click", handleSkip);

    // Escape key handler
    function handleEscape(event) {
      if (event.key === "Escape") {
        skipped = true;
      }
    }
    document.addEventListener("keydown", handleEscape);

    // Wait for Next button click
    function waitForNext() {
      return new Promise((resolve) => {
        function onClick() {
          if (skipped) {
            cleanup();
            resolve(false);
            return;
          }
          cleanup();
          resolve(true);
        }
        nextBtn.addEventListener("click", onClick, { once: true });
      });
    }

    function cleanup() {
      skipBtn.removeEventListener("click", handleSkip);
      skipAltBtn.removeEventListener("click", handleSkip);
      document.removeEventListener("keydown", handleEscape);
      untrap();
    }

    try {
      // Run through each script line
      for (let i = 0; i < script.length; i++) {
        if (skipped) break;

        const line = script[i];
        const target = SPOTLIGHT_TARGETS[i];

        // Update UI
        titleEl.textContent = line;
        subEl.textContent = i < totalSteps - 1 ? "Click Next to continue" : "Click Next to finish";
        stepNumEl.textContent = String(i + 1);

        // Show spotlight for this step
        if (target.selector) {
          await spotlight(target.selector, target.label);
        } else {
          await hideSpotlight();
        }

        // Speak the line via TTS (if voice enabled)
        if (app.voiceEnabled && typeof app.synthesizeAndPlay === "function") {
          try {
            await app.synthesizeAndPlay(`welcome-${i}`, line, voiceId, {});
          } catch (error) {
            console.warn(`Welcome TTS failed at step ${i}:`, error);
            // Continue without TTS — text is already shown
          }
        }

        // Wait for user to click Next (or Skip)
        const proceed = await waitForNext();
        if (!proceed) break;

        // Hide spotlight before next step
        await hideSpotlight();
      }
    } finally {
      // Cleanup
      cleanup();
      await hideSpotlight();
      overlay.hidden = true;
      overlay.removeAttribute("aria-modal");
    }

    // Mark tour as completed (or skipped)
    app.welcomeTourCompleted = true;
    app.welcomeTourVersion = 1;
    if (typeof app.saveUserSettings === "function") {
      await app.saveUserSettings();
    } else {
      // Fallback: write to localStorage directly
      try {
        localStorage.setItem("jerry.welcomeCompleted", "true");
        localStorage.setItem("jerry.welcomeVersion", "1");
        localStorage.setItem("jerry.welcomeEnabled", String(app.welcomeTourEnabled));
        localStorage.setItem("jerry.welcomePersonality", app.welcomePersonality || "formal");
      } catch {
        // Ignore
      }
    }

    return { completed: !skipped, skipped };
  }

  // Export
  window.startWelcomeTour = startWelcomeTour;
})();