/* Jerry AI Desktop — the Voice Agent stage.
 *
 * Renders the full-screen voice stage and mirrors agent events onto it:
 * the status orb, the phase line, the live transcript, the streaming
 * reply, and the one-time setup cards (speech recognition, Jerry's
 * voice, the optional wake word).
 *
 * This module NEVER calls invoke() — app.js stays the only invoke
 * caller (the same contract spectrum.js / ambient.js / welcome.js
 * follow). app.js wires the buttons through `init(handlers)` and feeds
 * backend state in through `renderStatus()` / `handleEvent()`.
 */
(() => {
  "use strict";

  const $ = (id) => document.getElementById(id);

  /* Plain-language phase lines. The wake-word variant is chosen by the
     caller from the backend status (`ready()`), because whether the
     user can say "Hey Jerry" depends on their model file. */
  const PHASE_TEXT = {
    starting: "Getting ready…",
    standbyWake: 'Say "Hey Jerry" to talk',
    standbyTalk: "Press Talk when you're ready",
    listening: "Listening…",
    thinking: "Thinking…",
    searching: "Searching the web…",
    speaking: "Speaking…",
    off: "The voice agent is off",
  };

  let handlers = null;
  let wakeReady = false;
  let phase = "starting";
  let running = false;
  let lastError = "";
  let flashTimer = null;

  /* ---- rendering ---- */

  function setPhase(next) {
    phase = next;
    const orb = $("voiceOrb");
    const label = $("voicePhase");
    if (!orb || !label) return;
    // The orb's data-phase drives its color/animation (styles.css);
    // the text is the plain-language line.
    const orbPhase =
      next === "standbyWake" || next === "standbyTalk"
        ? "standby"
        : next === "off"
          ? "off"
          : next;
    orb.dataset.phase = orbPhase;
    label.textContent = PHASE_TEXT[next] || PHASE_TEXT.starting;
    updateControls();
  }

  function updateControls() {
    const talk = $("voiceTalkBtn");
    const stop = $("voiceStopBtn");
    if (!talk || !stop) return;
    // One primary button, two roles: "Start voice agent" while off,
    // "Talk" while the agent waits for the user. Setup cards and mic
    // problems hide both — the cards own the screen in that case.
    const setupShowing = setupCardsVisible();
    const micBroken = !!lastError && !$("voiceTranscript");
    talk.hidden = setupShowing || micBroken || (running && phase !== "standbyTalk" && phase !== "standbyWake");
    talk.textContent = running ? "Talk" : "Start voice agent";
    stop.hidden = !running;
  }

  // Only the BLOCKING cards (speech recognition, Jerry's voice) hide
  // the controls — without them the agent cannot run. The wake-word
  // card is optional setup: Talk works right alongside it, so its
  // visibility must never gate the buttons.
  function setupCardsVisible() {
    const stt = $("voiceSttCard");
    const tts = $("voiceTtsCard");
    return (stt && !stt.hidden) || (tts && !tts.hidden);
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
    wakeReady = !!status.wake_word_ready;

    const sttCard = $("voiceSttCard");
    const ttsCard = $("voiceTtsCard");
    const wakeCard = $("voiceWakeCard");
    if (sttCard) sttCard.hidden = !!status.stt_ready;
    if (ttsCard) ttsCard.hidden = !!status.voice_ready;
    if (wakeCard) {
      // The wake word is optional: the card is a hint while it is
      // missing, and a quiet confirmation once it is there.
      wakeCard.hidden = !!status.wake_word_ready;
      const wakeStatus = $("voiceWakeStatus");
      if (wakeStatus && status.wake_word_model && status.wake_word_ready) {
        wakeStatus.textContent = "";
      }
    }
    const setup = $("voiceSetup");
    if (setup) {
      setup.hidden = status.stt_ready && status.voice_ready && status.wake_word_ready;
    }

    if (!status.mic_available) {
      showError(
        "Jerry couldn't find a microphone. Check that one is connected and allowed, then restart the voice agent."
      );
    } else if (lastError && lastError.indexOf("microphone") === -1) {
      // A stale error from an earlier attempt: clear it when the setup
      // state changed underneath (fresh status = fresh start).
      clearError();
    }

    if (!running) {
      setPhase(status.stt_ready && status.voice_ready && status.mic_available ? "off" : "starting");
    }
    updateControls();
  }

  /* ---- agent events (what the backend reports, moment to moment) ---- */

  function handleEvent(event) {
    if (!event || typeof event !== "object") return;
    switch (event.event) {
      case "state": {
        // The agent's four states. Standby picks the wake-word variant
        // of the hint line once the previous turn is over.
        if (event.state === "standby") {
          setPhase(wakeReady ? "standbyWake" : "standbyTalk");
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

  // The agent started cleanly: show the standby hint for the user's
  // setup (wake word or Talk) and the controls.
  function ready(status) {
    running = true;
    if (status) renderStatus(status);
    resetConversation();
    setPhase(wakeReady ? "standbyWake" : "standbyTalk");
  }

  // The agent stopped (user pressed Stop, or the mode switched away).
  function stopped() {
    running = false;
    setPhase("off");
  }

  // Download UI for the speech-recognition card (app.js drives it).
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

  function wakeStatus(text) {
    const el = $("voiceWakeStatus");
    if (el) el.textContent = text || "";
  }

  /* ---- wiring ---- */

  function init(h) {
    handlers = h || {};
    const talk = $("voiceTalkBtn");
    const stop = $("voiceStopBtn");
    const sttDownload = $("voiceSttDownload");
    const sttCancel = $("voiceSttCancel");
    const ttsDownload = $("voiceTtsDownload");
    const wakePick = $("voiceWakePick");
    if (talk) talk.addEventListener("click", () => handlers.onTalk && handlers.onTalk());
    if (stop) stop.addEventListener("click", () => handlers.onStop && handlers.onStop());
    if (sttDownload)
      sttDownload.addEventListener("click", () => handlers.onDownloadStt && handlers.onDownloadStt());
    if (sttCancel)
      sttCancel.addEventListener("click", () => handlers.onCancelStt && handlers.onCancelStt());
    if (ttsDownload)
      ttsDownload.addEventListener("click", () => handlers.onDownloadTts && handlers.onDownloadTts());
    if (wakePick)
      wakePick.addEventListener("click", () => handlers.onPickWake && handlers.onPickWake());
    setPhase("starting");
  }

  window.JerryVoice = {
    init,
    renderStatus,
    handleEvent,
    ready,
    stopped,
    showError,
    clearError,
    sttProgress,
    ttsProgress,
    wakeStatus,
  };
})();