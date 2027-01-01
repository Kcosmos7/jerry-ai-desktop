/* Jerry AI Desktop — the Voice Agent stage.
 *
 * Renders the full-screen voice stage and mirrors agent events onto it:
 * the status orb, the microphone badge, the phase line, the live
 * transcript, the streaming reply, and the one-time setup cards (speech
 * recognition, Jerry's voice).
 *
 * The wake word ships with the app (the user's own trained model,
 * bundled in the binary) — there is no wake-model picker any more. The
 * microphone badge is the one-glance answer to "when does Hey Jerry
 * work?": on means the agent is running and the wake word (or Talk)
 * will be heard.
 *
 * This module NEVER calls invoke() — app.js stays the only invoke
 * caller (the same contract spectrum.js / ambient.js / welcome.js
 * follow). app.js wires the buttons through `init(handlers)` and feeds
 * backend state in through `renderStatus()` / `handleEvent()`.
 */
(() => {
  "use strict";

  const $ = (id) => document.getElementById(id);

  /* Plain-language phase lines. */
  const PHASE_TEXT = {
    starting: "Getting ready…",
    setup: "One moment — finish the setup below.",
    off: "The voice agent is off. Press Start to turn the microphone on.",
    nomic: "No microphone found.",
    standby: 'Say "Hey Jerry" — or press Talk',
    listening: "Listening…",
    thinking: "Thinking…",
    searching: "Searching the web…",
    speaking: "Speaking…",
  };

  let handlers = null;
  let phase = "starting";
  let running = false;
  let booting = false; // a start is in flight: don't flash the off state
  let micOk = true;
  let lastError = "";
  let flashTimer = null;

  /* ---- rendering ---- */

  function setPhase(next) {
    phase = next;
    const orb = $("voiceOrb");
    const label = $("voicePhase");
    if (!orb || !label) return;
    // The orb's data-phase drives its color/animation (styles.css);
    // setup/nomic get the inactive "off" look.
    const orbPhase = ["listening", "thinking", "searching", "speaking"].includes(next)
      ? next
      : next === "standby"
        ? "standby"
        : "off";
    orb.dataset.phase = orbPhase;
    label.textContent = PHASE_TEXT[next] || PHASE_TEXT.starting;
    updateControls();
  }

  function updateBadge() {
    const badge = $("voiceMicBadge");
    const text = $("voiceMicBadgeText");
    if (!badge) return;
    badge.dataset.on = String(running);
    if (text) text.textContent = running ? "Microphone on" : "Microphone off";
  }

  // Only the BLOCKING cards (speech recognition, Jerry's voice) hide the
  // controls — without them the agent cannot run.
  function setupCardsVisible() {
    const stt = $("voiceSttCard");
    const tts = $("voiceTtsCard");
    return (stt && !stt.hidden) || (tts && !tts.hidden);
  }

  function updateControls() {
    const talk = $("voiceTalkBtn");
    const stop = $("voiceStopBtn");
    if (!talk || !stop) return;
    const setupShowing = setupCardsVisible();
    stop.hidden = !running;
    if (!running) {
      // Off: the primary button starts the agent (setup blocks it).
      talk.hidden = setupShowing || !micOk;
      talk.textContent = "Start voice agent";
    } else {
      // Running: Talk is offered only in Standby — the wake word is the
      // other way in.
      talk.hidden = setupShowing || !micOk || phase !== "standby";
      talk.textContent = "Talk";
    }
  }

  function showError(message) {
    lastError = message || "";
    const box = $("voiceError");
    if (!box) return;
    box.textContent = lastError;
    box.hidden = !lastError;
    updateControls();
  }

  function clearError() {
    lastError = "";
    const box = $("voiceError");
    if (box) {
      box.textContent = "";
      box.hidden = true;
    }
  }

  function setTranscript(text, final) {
    const el = $("voiceTranscript");
    if (!el) return;
    el.textContent = text || "";
    el.hidden = !text;
    el.classList.toggle("final", !!final);
  }

  function appendReply(text) {
    const el = $("voiceReply");
    if (!el) return;
    const current = el.textContent.trim();
    el.textContent = current ? current + " " + text : text;
    el.hidden = false;
  }

  function resetConversation() {
    setTranscript("", false);
    const el = $("voiceReply");
    if (el) {
      el.textContent = "";
      el.hidden = true;
    }
    clearError();
  }

  /* ---- status (what the backend says is set up) ---- */

  function renderStatus(status) {
    if (!status) return;
    micOk = status.mic_available !== false;

    const sttCard = $("voiceSttCard");
    const ttsCard = $("voiceTtsCard");
    if (sttCard) sttCard.hidden = !!status.stt_ready;
    if (ttsCard) ttsCard.hidden = !!status.voice_ready;
    const setup = $("voiceSetup");
    if (setup) setup.hidden = status.stt_ready && status.voice_ready;

    if (!micOk) {
      showError(
        "Jerry couldn't find a microphone. Check that one is connected and allowed, then press Start."
      );
    }

    if (!running && !booting) {
      if (!micOk) setPhase("nomic");
      else if (setupCardsVisible()) setPhase("setup");
      else setPhase("off");
    }
    updateBadge();
    updateControls();
  }

  /* ---- agent events (what the backend reports, moment to moment) ---- */

  function handleEvent(event) {
    if (!event || typeof event !== "object") return;
    switch (event.event) {
      case "state": {
        if (event.state === "standby") {
          setPhase("standby");
          resetConversation();
        } else if (event.state === "listening") {
          setPhase("listening");
          clearError();
        } else if (event.state === "thinking") {
          setPhase("thinking");
        } else if (event.state === "speaking") {
          setPhase("speaking");
        }
        break;
      }
      case "wake_detected": {
        // A brief flash so the wake feels physical, then the listening
        // pulse takes over. The class comes off when the one-shot ring
        // finishes — while it sits on the orb it would own the halo's
        // animation property and mute the pulse.
        const orb = $("voiceOrb");
        if (orb) {
          orb.classList.remove("flash");
          // Force a reflow so the animation restarts even on a
          // back-to-back wake.
          void orb.offsetWidth;
          orb.classList.add("flash");
          clearTimeout(flashTimer);
          flashTimer = setTimeout(() => orb.classList.remove("flash"), 650);
        }
        resetConversation();
        setPhase("listening");
        break;
      }
      case "partial_transcript":
        setTranscript(event.text || "", false);
        break;
      case "final_transcript":
        setTranscript(event.text || "", true);
        // A new turn: Jerry's last reply makes way for the new one.
        {
          const el = $("voiceReply");
          if (el) {
            el.textContent = "";
            el.hidden = true;
          }
        }
        break;
      case "searching":
        setPhase("searching");
        break;
      case "reply":
        appendReply(event.text || "");
        break;
      case "reply_done":
        // The text is complete; the orb keeps speaking until the
        // state event says otherwise.
        break;
      case "rms": {
        // Loudness drives the orb's pulse while Jerry speaks. Written
        // as a CSS variable so styles.css owns the look (~30 events/s
        // is cheap for a custom property write).
        const orb = $("voiceOrb");
        if (orb) {
          const value = Math.max(0, Math.min(1, Number(event.value) || 0));
          orb.style.setProperty("--voice-rms", value.toFixed(3));
        }
        break;
      }
      case "error":
        showError(event.message || "Something went wrong with the voice agent.");
        break;
      default:
        break;
    }
  }

  /* ---- lifecycle hooks app.js calls ---- */

  // A start is in flight (status check + agent start): show "Getting
  // ready…" so the off state never flashes during a fast start.
  function starting() {
    booting = true;
    setPhase("starting");
  }

  // The agent started cleanly: microphone on, standby hint, controls.
  function ready(status) {
    if (status) renderStatus(status);
    running = true;
    booting = false;
    resetConversation();
    setPhase("standby");
    updateBadge();
    updateControls();
  }

  // The agent stopped (user pressed Turn off, or the mode switched away).
  function stopped() {
    running = false;
    booting = false;
    setPhase("off");
    updateBadge();
    updateControls();
  }

  // Download UI for the setup cards (app.js drives them).
  function sttProgress(text, showCancel) {
    const el = $("voiceSttProgress");
    const cancel = $("voiceSttCancel");
    if (el) {
      el.textContent = text || "";
      el.hidden = !text;
    }
    if (cancel) cancel.hidden = !showCancel;
    const button = $("voiceSttDownload");
    if (button) {
      button.hidden = !!text && text.indexOf("%") !== -1;
      button.disabled = !!text;
    }
  }

  function ttsProgress(text) {
    const el = $("voiceTtsProgress");
    if (el) {
      el.textContent = text || "";
      el.hidden = !text;
    }
    const button = $("voiceTtsDownload");
    if (button) {
      button.disabled = !!text;
      button.textContent = text ? "Downloading…" : "Download Jerry's voice (~65 MB)";
    }
  }

  /* ---- wiring ---- */

  function init(h) {
    handlers = h || {};
    const talk = $("voiceTalkBtn");
    const stop = $("voiceStopBtn");
    const sttDownload = $("voiceSttDownload");
    const sttCancel = $("voiceSttCancel");
    const ttsDownload = $("voiceTtsDownload");
    if (talk) talk.addEventListener("click", () => handlers.onTalk && handlers.onTalk());
    if (stop) stop.addEventListener("click", () => handlers.onStop && handlers.onStop());
    if (sttDownload)
      sttDownload.addEventListener("click", () => handlers.onDownloadStt && handlers.onDownloadStt());
    if (sttCancel)
      sttCancel.addEventListener("click", () => handlers.onCancelStt && handlers.onCancelStt());
    if (ttsDownload)
      ttsDownload.addEventListener("click", () => handlers.onDownloadTts && handlers.onDownloadTts());
    setPhase("starting");
  }

  window.JerryVoice = {
    init,
    renderStatus,
    handleEvent,
    starting,
    ready,
    stopped,
    showError,
    clearError,
    sttProgress,
    ttsProgress,
  };
})();