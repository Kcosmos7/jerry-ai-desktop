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
  // Once the user folds the generation panel, respect it for the rest of
  // the session — new turns arrive expanded again only if they unfold it.
  let genUserCollapsed = false;

  /* ---- Search-details pane state ----
   * The pane follows one search cycle: query → split (results/page over
   * info / condense-reasoning / notes) → merged live answer →
   * auto-close. `searchDismissed` remembers a manual × for the rest of
   * the cycle — late events from that search don't reopen it; the next
   * `searching` event starts a fresh cycle and clears the flag. The
   * close countdown only runs once the reply finished streaming
   * (`answerDone`, armed at the `reply_done` event — the speaking
   * state fires mid-stream, too early) and only in the merged shape;
   * hovering the pane pauses it (the remaining time is kept, not
   * reset). An interrupted turn never sends `reply_done` — the
   * `listening` state arms it instead. */
  let searchPanelSecs = 2;
  let searchDismissed = false;
  let paneOpen = false;
  let notesShown = false;
  let answerShown = false; // the merged pane is showing the live answer
  let answerDone = false;  // the reply finished — the countdown may run
  // Reasoning that streamed while the pane was still split: it may be
  // the final stream's thinking (rendered when the merge happens) or a
  // tool round's (dropped the moment the next tool event lands — that
  // round turned out not to be the answer).
  let pendingAnswerReasoning = "";
  let searchTimer = null;
  let searchTimerStartedAt = 0;
  let searchTimerRemaining = 0;
  let searchHideTimer = null;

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
    const newChat = $("voiceNewBtn");
    if (!talk || !stop) return;
    const setupShowing = setupCardsVisible();
    stop.hidden = !running;
    // "New voice chat" is available whenever the setup cards aren't
    // owning the screen — running or off, it resets the conversation
    // and (re)starts the agent against the fresh one.
    if (newChat) newChat.hidden = setupShowing || !micOk;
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

  // The generation view: reasoning (muted, separate) + answer, streaming
  // token by token. Cleared at the start of every turn — the panel always
  // shows what Jerry is generating right now. The user's fold choice is
  // kept (genUserCollapsed); only the content resets.
  function clearGeneration() {
    const panel = $("voiceGeneration");
    if (panel) panel.hidden = true;
    const block = $("voiceGenReasoningBlock");
    if (block) block.hidden = true;
    const reasoning = $("voiceGenReasoningText");
    if (reasoning) reasoning.textContent = "";
    const answer = $("voiceGenAnswerText");
    if (answer) answer.textContent = "";
  }

  function resetConversation() {
    setTranscript("", false);
    clearGeneration();
    clearError();
    closeSearchPane();
  }

  /* ---- Search-details pane ---- */

  function setSearchPanelSecs(seconds) {
    const value = Number(seconds);
    searchPanelSecs = Number.isFinite(value)
      ? Math.min(10, Math.max(2, Math.round(value)))
      : 2;
  }

  function clearSearchTimer() {
    if (searchTimer !== null) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
  }

  function startCloseTimer() {
    clearSearchTimer();
    searchTimerRemaining = searchPanelSecs * 1000;
    searchTimerStartedAt = Date.now();
    // Already hovering (the pointer sat on the pane while the answer
    // streamed): start paused — no mouseenter will fire to pause it,
    // so schedule only when the pointer is elsewhere. mouseleave
    // resumes with the full remaining time.
    const pane = $("voiceSearchPane");
    if (pane && pane.matches(":hover")) return;
    searchTimer = setTimeout(() => {
      searchTimer = null;
      closeSearchPane();
    }, searchTimerRemaining);
  }

  function pauseCloseTimer() {
    if (searchTimer === null) return;
    clearTimeout(searchTimer);
    searchTimer = null;
    const elapsed = Date.now() - searchTimerStartedAt;
    searchTimerRemaining = Math.max(0, searchTimerRemaining - elapsed);
  }

  function resumeCloseTimer() {
    // The countdown exists only once the reply finished streaming —
    // a hover that ends mid-generation must not open the gate early.
    if (searchTimer !== null || !paneOpen || !notesShown || !answerDone) return;
    if (searchTimerRemaining <= 0) {
      closeSearchPane();
      return;
    }
    searchTimerStartedAt = Date.now();
    searchTimer = setTimeout(() => {
      searchTimer = null;
      closeSearchPane();
    }, searchTimerRemaining);
  }

  function stopFrame() {
    const frame = $("voiceSearchFrame");
    if (frame) frame.removeAttribute("src");
  }

  function resetSearchPaneContent() {
    const list = $("voiceSearchResults");
    if (list) {
      list.hidden = false;
      list.replaceChildren();
    }
    const page = $("voiceSearchPage");
    if (page) page.hidden = true;
    stopFrame();
    const frame = $("voiceSearchFrame");
    if (frame) frame.hidden = true;
    const text = $("voiceSearchPageText");
    if (text) text.textContent = "";
    const wrap = $("voiceSearchPageTextWrap");
    if (wrap) wrap.hidden = true;
    const notice = $("voiceSearchPageNotice");
    if (notice) {
      notice.hidden = true;
      notice.textContent = "";
    }
    const toggle = $("voiceSearchTextToggle");
    if (toggle) {
      toggle.hidden = true;
      toggle.textContent = "Show the text Jerry read";
      toggle.setAttribute("aria-expanded", "false");
    }
    const info = $("voiceSearchInfo");
    if (info) {
      info.hidden = true;
      info.textContent = "";
    }
    const reasoning = $("voiceSearchReasoning");
    if (reasoning) {
      reasoning.hidden = true;
      reasoning.textContent = "";
    }
    const condensing = $("voiceSearchCondensing");
    if (condensing) {
      condensing.hidden = true;
      condensing.textContent = "";
    }
    const notes = $("voiceSearchNotes");
    if (notes) {
      notes.textContent = "";
      notes.hidden = true;
    }
    const answerBlock = $("voiceSearchAnswerReasoningBlock");
    if (answerBlock) answerBlock.hidden = true;
    const answerReasoning = $("voiceSearchAnswerReasoning");
    if (answerReasoning) answerReasoning.textContent = "";
    const answer = $("voiceSearchAnswer");
    if (answer) {
      answer.textContent = "";
      answer.hidden = true;
    }
    const label = $("voiceSearchBottomLabel");
    if (label) label.textContent = "Sent to Jerry";
  }

  function openSearchPane(query) {
    const pane = $("voiceSearchPane");
    const stage = $("voiceStage");
    if (!pane || !stage) return;
    searchDismissed = false;
    notesShown = false;
    answerShown = false;
    answerDone = false;
    pendingAnswerReasoning = "";
    clearSearchTimer();
    if (searchHideTimer !== null) {
      clearTimeout(searchHideTimer);
      searchHideTimer = null;
    }
    resetSearchPaneContent();
    pane.dataset.mode = "query";
    const title = $("voiceSearchTitle");
    if (title) title.textContent = "Searching the web…";
    const queryEl = $("voiceSearchQuery");
    if (queryEl) queryEl.textContent = query || "";
    pane.hidden = false;
    // Let the pane lay out at flex-basis 0 first, so adding the class
    // animates the slide instead of jumping straight to half width.
    void pane.offsetWidth;
    stage.classList.add("search-open");
    paneOpen = true;
  }

  function closeSearchPane() {
    const pane = $("voiceSearchPane");
    const stage = $("voiceStage");
    clearSearchTimer();
    stopFrame();
    if (paneOpen) {
      paneOpen = false;
      if (stage) stage.classList.remove("search-open");
      // Keep the pane in layout until the slide-back finishes, then
      // hide it (a reopen clears this timer).
      if (searchHideTimer !== null) clearTimeout(searchHideTimer);
      searchHideTimer = setTimeout(() => {
        searchHideTimer = null;
        if (!paneOpen && pane) pane.hidden = true;
      }, 480);
    } else if (pane) {
      pane.hidden = true;
    }
  }

  // Fallback merge: the reply reached speech without a single streamed
  // token landing here (or the answer view never opened) — show
  // whatever the lower half already holds (the exact text the model
  // was given, or the notes). The close countdown is armed by
  // finishSearchCycle, never here.
  function mergeSearchPane(finalText) {
    const pane = $("voiceSearchPane");
    if (!pane || searchDismissed) return;
    pane.dataset.mode = "merged";
    const title = $("voiceSearchTitle");
    if (title) title.textContent = "Notes Jerry is using";
    const label = $("voiceSearchMergedLabel");
    if (label) label.textContent = "Notes Jerry is using";
    const answerBlock = $("voiceSearchAnswerReasoningBlock");
    if (answerBlock) answerBlock.hidden = true;
    const answerReasoning = $("voiceSearchAnswerReasoning");
    if (answerReasoning) answerReasoning.textContent = "";
    const answer = $("voiceSearchAnswer");
    if (answer) {
      answer.hidden = true;
      answer.textContent = "";
    }
    const notes = $("voiceSearchNotes");
    if (notes) {
      notes.hidden = false;
      notes.textContent = finalText || "";
      notes.scrollTop = 0;
    }
    stopFrame();
    notesShown = true;
    answerShown = false;
  }

  // The main thread's stream has begun: the two halves become one live
  // answer view — the conversation's reasoning muted above (any
  // thinking stashed while split — the final stream's, never a tool
  // round's, which the tool events already dropped), the exact answer
  // below, streaming token by token beside the center panel.
  function mergeSearchPaneForAnswer(reasoningText) {
    const pane = $("voiceSearchPane");
    if (!pane || searchDismissed || pane.dataset.mode !== "split") return;
    pane.dataset.mode = "merged";
    const title = $("voiceSearchTitle");
    if (title) title.textContent = "Jerry's reply";
    const label = $("voiceSearchMergedLabel");
    if (label) label.textContent = "Jerry's reply";
    const notes = $("voiceSearchNotes");
    if (notes) {
      notes.hidden = true;
      notes.textContent = "";
    }
    const answerBlock = $("voiceSearchAnswerReasoningBlock");
    const answerReasoning = $("voiceSearchAnswerReasoning");
    if (answerReasoning) answerReasoning.textContent = reasoningText || "";
    if (answerBlock) answerBlock.hidden = !reasoningText;
    const answer = $("voiceSearchAnswer");
    if (answer) {
      answer.hidden = true;
      answer.textContent = "";
    }
    stopFrame();
    notesShown = true;
    answerShown = true;
  }

  // Fallback: the pane reaches speech with its lower half still split
  // (a snippets-only answer whose tokens never arrived here) — merge
  // into whatever that half holds. Returns whether the pane now shows
  // something worth reading.
  function mergeSearchPaneFromBottom() {
    const pane = $("voiceSearchPane");
    if (!pane || !paneOpen || notesShown) return true;
    if (pane.dataset.mode !== "split") return pane.dataset.mode === "merged";
    const condensing = $("voiceSearchCondensing");
    const info = $("voiceSearchInfo");
    const text =
      (condensing && condensing.textContent) || (info && info.textContent) || "";
    if (!text) return false;
    mergeSearchPane(text);
    return true;
  }

  // The reply finished streaming (the agent is speaking now): merge
  // anything still split, then arm the auto-close countdown. This is
  // the single place the countdown starts — the pane lives exactly as
  // long as the user needs to read the answer.
  function finishSearchCycle() {
    if (!paneOpen || searchDismissed) return;
    const pane = $("voiceSearchPane");
    if (!pane) return;
    const mode = pane.dataset.mode;
    if (mode === "split" && !mergeSearchPaneFromBottom()) {
      closeSearchPane(); // nothing worth showing — don't linger
      return;
    }
    if (mode === "query") {
      closeSearchPane(); // the search never produced anything to merge
      return;
    }
    answerDone = true;
    startCloseTimer();
  }

  function renderSearchResults(results) {
    const list = $("voiceSearchResults");
    if (!list) return;
    list.hidden = false;
    list.replaceChildren();
    if (!results || !results.length) {
      const empty = document.createElement("li");
      empty.className = "vs-result";
      const note = document.createElement("p");
      note.className = "vs-result-snippet";
      note.textContent = "No results came back.";
      empty.appendChild(note);
      list.appendChild(empty);
      return;
    }
    for (const result of results) {
      const item = document.createElement("li");
      item.className = "vs-result";
      item.dataset.index = String(result.index);

      const head = document.createElement("div");
      head.className = "vs-result-head";
      const badge = document.createElement("span");
      badge.className = "vs-result-index";
      badge.textContent = String(result.index);
      const title = document.createElement("span");
      title.className = "vs-result-title";
      title.textContent = result.title || result.url || "";
      head.appendChild(badge);
      head.appendChild(title);

      const snippet = document.createElement("p");
      snippet.className = "vs-result-snippet";
      snippet.textContent = result.snippet || "";

      const url = document.createElement("p");
      url.className = "vs-result-url";
      url.textContent = result.url || "";

      const pickedNote = document.createElement("p");
      pickedNote.className = "vs-result-picked-note";
      pickedNote.textContent = "Jerry is reading this one";

      item.appendChild(head);
      item.appendChild(snippet);
      item.appendChild(url);
      item.appendChild(pickedNote);
      list.appendChild(item);
    }
  }

  function showSearchPage(event) {
    const pane = $("voiceSearchPane");
    if (!pane || searchDismissed) return;
    pane.dataset.mode = "split";
    const title = $("voiceSearchTitle");
    if (title) title.textContent = `Reading page ${event.index}…`;

    const list = $("voiceSearchResults");
    if (list) list.hidden = true;
    const page = $("voiceSearchPage");
    if (page) page.hidden = false;

    const pageTitle = $("voiceSearchPageTitle");
    if (pageTitle) pageTitle.textContent = event.title || event.url || "";
    const pageUrl = $("voiceSearchPageUrl");
    if (pageUrl) pageUrl.textContent = event.url || "";

    const text = $("voiceSearchPageText");
    if (text) text.textContent = event.text || "";
    const wrap = $("voiceSearchPageTextWrap");
    const notice = $("voiceSearchPageNotice");
    const frame = $("voiceSearchFrame");
    const toggle = $("voiceSearchTextToggle");
    const canEmbed = !event.embed_refused && /^https?:\/\//i.test(event.url || "");

    if (notice) {
      notice.hidden = canEmbed;
      notice.textContent = canEmbed
        ? ""
        : "This page refused a live view — showing the text Jerry read instead.";
    }
    if (frame) {
      if (canEmbed) {
        frame.hidden = false;
        frame.src = event.url;
      } else {
        frame.hidden = true;
        frame.removeAttribute("src");
      }
    }
    if (wrap) wrap.hidden = canEmbed;
    if (toggle) {
      toggle.hidden = !canEmbed;
      toggle.textContent = "Show the text Jerry read";
      toggle.setAttribute("aria-expanded", "false");
    }
    const label = $("voiceSearchBottomLabel");
    const condensing = $("voiceSearchCondensing");
    if (label && (!condensing || !condensing.textContent)) {
      label.textContent = "Fetching the pages Jerry picked…";
    }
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
          // An interrupted turn (Esc mid-stream) never sends
          // reply_done — the turn just ends. Close the cycle here if
          // it is still open; the normal path already armed the
          // countdown at reply_done and skips this.
          if (paneOpen && !answerDone) finishSearchCycle();
        } else if (event.state === "thinking") {
          setPhase("thinking");
          // A new turn: last turn's generation makes way for this one's —
          // and any pane still open belongs to the previous turn (its
          // auto-close may not have fired yet), so it must never catch
          // this turn's answer.
          closeSearchPane();
          clearGeneration();
        } else if (event.state === "speaking") {
          // Mid-stream: the first sentence started playing while the
          // answer is still generating. Nothing to settle yet — the
          // countdown arms at reply_done (stream complete).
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
        break;
      case "searching":
        setPhase("searching");
        openSearchPane(event.query || "");
        break;
      case "search_results": {
        pendingAnswerReasoning = "";
        if (searchDismissed) break;
        const pane = $("voiceSearchPane");
        if (pane) {
          pane.dataset.mode = "split";
          const title = $("voiceSearchTitle");
          if (title) title.textContent = "Search results";
        }
        renderSearchResults(event.results || []);
        break;
      }
      case "search_info": {
        pendingAnswerReasoning = "";
        if (searchDismissed) break;
        const label = $("voiceSearchBottomLabel");
        if (label) label.textContent = "Sent to Jerry";
        const info = $("voiceSearchInfo");
        if (info) {
          info.textContent = event.text || "";
          info.hidden = false;
        }
        const condensing = $("voiceSearchCondensing");
        if (condensing) condensing.hidden = true;
        break;
      }
      case "search_picked": {
        // A tool round is executing — reasoning that streamed before
        // it belonged to that round, not to the answer.
        pendingAnswerReasoning = "";
        if (searchDismissed) break;
        const picked = new Set((event.indices || []).map((n) => String(n)));
        for (const item of document.querySelectorAll("#voiceSearchResults .vs-result")) {
          item.classList.toggle("picked", picked.has(item.dataset.index));
        }
        const label = $("voiceSearchBottomLabel");
        const condensing = $("voiceSearchCondensing");
        if (label && (!condensing || !condensing.textContent)) {
          label.textContent = "Reading the pages Jerry picked…";
        }
        break;
      }
      case "search_page":
        pendingAnswerReasoning = "";
        showSearchPage(event);
        break;
      case "search_condensing": {
        pendingAnswerReasoning = "";
        if (searchDismissed) break;
        const pane = $("voiceSearchPane");
        if (pane) {
          pane.dataset.mode = "split";
          const title = $("voiceSearchTitle");
          if (title) title.textContent = "Jerry is condensing the pages…";
        }
        const info = $("voiceSearchInfo");
        if (info) info.hidden = true;
        if (event.reasoning) {
          // The condense conversation's own thinking, streamed live
          // above the notes it is writing (the second generation
          // panel) — muted and italic, like the center's reasoning.
          const label = $("voiceSearchBottomLabel");
          if (label) label.textContent = "Thinking…";
          const reasoning = $("voiceSearchReasoning");
          if (reasoning) {
            reasoning.hidden = false;
            reasoning.textContent += event.text || "";
            reasoning.scrollTop = reasoning.scrollHeight;
          }
          break;
        }
        const label = $("voiceSearchBottomLabel");
        if (label) label.textContent = "Condensing…";
        const condensing = $("voiceSearchCondensing");
        if (condensing) {
          condensing.hidden = false;
          condensing.textContent += event.text || "";
          condensing.scrollTop = condensing.scrollHeight;
        }
        break;
      }
      case "search_notes": {
        // The tool round is complete: the exact notes are what the main
        // model was handed — keep them in the lower half (filling it if
        // the condense pass failed over to plain excerpts with no
        // streamed deltas). The pane itself merges into the final
        // answer when that stream begins; nothing closes yet.
        pendingAnswerReasoning = "";
        if (searchDismissed) break;
        const label = $("voiceSearchBottomLabel");
        if (label) label.textContent = "Notes ready — Jerry is writing the reply…";
        const condensing = $("voiceSearchCondensing");
        if (condensing && !condensing.textContent) {
          const info = $("voiceSearchInfo");
          if (info) info.hidden = true;
          condensing.hidden = false;
          condensing.textContent = event.text || "";
        }
        break;
      }
      case "reply":
        // The sentence-level reply event still arrives (wire contract),
        // but the generation panel is the stage's text view now — the
        // answer streams there token by token.
        break;
      case "generation": {
        const text = event.text || "";
        if (!text) break;
        const panel = $("voiceGeneration");
        if (panel) panel.hidden = false;
        if (!genUserCollapsed) {
          const toggle = $("voiceGenToggle");
          const body = $("voiceGenBody");
          if (toggle) toggle.setAttribute("aria-expanded", "true");
          if (body) body.hidden = false;
        }
        if (event.reasoning) {
          const block = $("voiceGenReasoningBlock");
          const el = $("voiceGenReasoningText");
          if (block) block.hidden = false;
          if (el) el.textContent += text;
        } else {
          const el = $("voiceGenAnswerText");
          if (el) el.textContent += text;
        }
        // The search pane is the second generation panel on a search
        // turn. While the pane is split, REASONING is only stashed —
        // it might be a tool round's thinking (dropped when that
        // round's tool event lands) or the final stream's (rendered at
        // the merge). PROSE proves the answer has begun: that first
        // answer token merges the halves — reasoning first, then the
        // exact answer — and every later token streams in beside the
        // center panel.
        if (paneOpen && !searchDismissed) {
          const pane = $("voiceSearchPane");
          const mode = pane ? pane.dataset.mode : "";
          if (mode === "split") {
            if (event.reasoning) {
              pendingAnswerReasoning += text;
            } else {
              const stash = pendingAnswerReasoning;
              pendingAnswerReasoning = "";
              mergeSearchPaneForAnswer(stash);
              const el = $("voiceSearchAnswer");
              if (el && answerShown) {
                el.hidden = false;
                el.textContent += text;
                el.scrollTop = el.scrollHeight;
              }
            }
          } else if (mode === "merged" && answerShown) {
            if (event.reasoning) {
              const block = $("voiceSearchAnswerReasoningBlock");
              const el = $("voiceSearchAnswerReasoning");
              if (block) {
                block.hidden = false;
                el.textContent += text;
                block.scrollTop = block.scrollHeight;
              }
            } else {
              const el = $("voiceSearchAnswer");
              if (el) {
                el.hidden = false;
                el.textContent += text;
                el.scrollTop = el.scrollHeight;
              }
            }
          }
        }
        // Follow the generation: keep the newest tokens visible while
        // streaming (the panel scrolls; the user can scroll up freely
        // once generation settles — and during it, this only runs
        // while the panel is expanded).
        const genBody = $("voiceGenBody");
        if (genBody && !genBody.hidden) genBody.scrollTop = genBody.scrollHeight;
        break;
      }
      case "reply_done":
        // The answer finished streaming (exactly once per turn, after
        // the final stream — never after the SEARCH: divergence): the
        // pane's close countdown starts now, and anything still split
        // merges into what the lower half holds. The orb keeps
        // speaking until the state event says otherwise.
        finishSearchCycle();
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
        closeSearchPane();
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
    closeSearchPane();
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
    const newChat = $("voiceNewBtn");
    const sttDownload = $("voiceSttDownload");
    const sttCancel = $("voiceSttCancel");
    const ttsDownload = $("voiceTtsDownload");
    if (talk) talk.addEventListener("click", () => handlers.onTalk && handlers.onTalk());
    if (stop) stop.addEventListener("click", () => handlers.onStop && handlers.onStop());
    if (newChat)
      newChat.addEventListener("click", () => handlers.onNewVoiceChat && handlers.onNewVoiceChat());
    if (sttDownload)
      sttDownload.addEventListener("click", () => handlers.onDownloadStt && handlers.onDownloadStt());
    if (sttCancel)
      sttCancel.addEventListener("click", () => handlers.onCancelStt && handlers.onCancelStt());
    if (ttsDownload)
      ttsDownload.addEventListener("click", () => handlers.onDownloadTts && handlers.onDownloadTts());

    // Search pane: × dismisses it for this search cycle; hovering
    // pauses the merged-notes countdown (resumed with the time that
    // was left, so reading never races the timer).
    const searchPane = $("voiceSearchPane");
    const searchClose = $("voiceSearchClose");
    if (searchClose) {
      searchClose.addEventListener("click", () => {
        searchDismissed = true;
        closeSearchPane();
      });
    }
    if (searchPane) {
      searchPane.addEventListener("mouseenter", pauseCloseTimer);
      searchPane.addEventListener("mouseleave", resumeCloseTimer);
    }
    const textToggle = $("voiceSearchTextToggle");
    if (textToggle) {
      textToggle.addEventListener("click", () => {
        const wrap = $("voiceSearchPageTextWrap");
        if (!wrap) return;
        const showing = !wrap.hidden;
        wrap.hidden = showing;
        textToggle.textContent = showing
          ? "Show the text Jerry read"
          : "Hide the text Jerry read";
        textToggle.setAttribute("aria-expanded", String(!showing));
      });
    }
    const frame = $("voiceSearchFrame");
    if (frame) {
      frame.addEventListener("error", () => {
        // The live page failed to load — fall back to the scraped text
        // with the same plain-language notice the refusal path uses.
        const page = $("voiceSearchPage");
        if (!page || page.hidden || frame.hidden) return;
        frame.hidden = true;
        const notice = $("voiceSearchPageNotice");
        if (notice) {
          notice.hidden = false;
          notice.textContent =
            "The live page couldn't load — showing the text Jerry read instead.";
        }
        const wrap = $("voiceSearchPageTextWrap");
        if (wrap) wrap.hidden = false;
        const toggle = $("voiceSearchTextToggle");
        if (toggle) toggle.hidden = true;
      });
    }

    // The generation panel folds/unfolds; a user fold is respected for
    // the session (new turns don't force it open again).
    const genToggle = $("voiceGenToggle");
    if (genToggle) {
      genToggle.addEventListener("click", () => {
        const expanded = genToggle.getAttribute("aria-expanded") === "true";
        genUserCollapsed = expanded;
        genToggle.setAttribute("aria-expanded", String(!expanded));
        const body = $("voiceGenBody");
        if (body) body.hidden = expanded;
      });
    }
    setPhase("starting");
  }

  window.JerryVoice = {
    init,
    renderStatus,
    handleEvent,
    // The stage's current phase — app.js's Escape handling asks here
    // what "interrupt" should mean right now.
    getPhase: () => phase,
    starting,
    ready,
    stopped,
    showError,
    clearError,
    sttProgress,
    ttsProgress,
    // app.js pushes the General-settings value here (2–10s); the stage
    // never reads storage or invokes anything itself.
    setSearchPanelSecs,
  };
})();