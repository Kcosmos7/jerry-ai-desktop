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

  /* Direct .gguf downloads where available; empty = friendly notice instead of a button action. */
  const MODEL_DOWNLOAD_LINKS = {
    // Ministral-3-3B-Instruct-2512 Q5_K_M — ~2.3 GiB, verified live (HF CDN attachment redirect).
    ministral:
      "https://huggingface.co/mistralai/Ministral-3-3B-Instruct-2512-GGUF/resolve/main/Ministral-3-3B-Instruct-2512-Q5_K_M.gguf",
    // Gemma4-12B QAT Uncensored (HauhauCS Balanced) Q4_K_M — ~6.9 GiB, verified live.
    gemma:
      "https://huggingface.co/HauhauCS/Gemma4-12B-QAT-Uncensored-HauhauCS-Balanced/resolve/main/Gemma4-12B-QAT-Uncensored-HauhauCS-Balanced-Q4_K_M.gguf",
    // L3-8B-Lunaris-v1-heretic Q5_K_S — ~5.2 GiB, verified live.
    lunaris:
      "https://huggingface.co/mradermacher/L3-8B-Lunaris-v1-heretic-GGUF/resolve/main/L3-8B-Lunaris-v1-heretic.Q5_K_S.gguf",
    // Gemma4 MTP draft head for speculative decoding (~60% faster generation) — ~242 MB, verified live.
    gemmaMtp:
      "https://huggingface.co/HauhauCS/Gemma4-12B-QAT-Uncensored-HauhauCS-Balanced/resolve/main/mtp-gemma-4-12B-it.gguf",
  };

  const MODELS = [
    {
      key: "ministral",
      label: "Ministral 3 3B",
      dot: "var(--dot-ministral)",
      desc: "Reasoning & step-by-step thinking",
      required: true,
      stepTitle: "Set up your first model",
      stepSub:
        "Jerry needs a model file to think with. Start with Ministral 3 3B — the reasoning model.",
    },
    {
      key: "gemma",
      label: "Gemma 12B QAT Q4",
      dot: "var(--dot-gemma)",
      desc: "General purpose assistant",
      required: false,
      stepTitle: "Add a general model",
      stepSub:
        "Gemma is great for everyday questions. Add it now, or skip and add it later.",
    },
    {
      key: "lunaris",
      label: "Lunaris 8B",
      dot: "var(--dot-lunaris)",
      desc: "Uncensored & creative",
      required: false,
      stepTitle: "Add a creative model",
      stepSub:
        "Lunaris is for storytelling and open-ended writing. Optional — skip if you like.",
    },
  ];

  const app = {
    snapshot: null,
    current: null,
    conversations: [],
    selectedModel: localStorage.getItem("jerry.model") || "ministral",
    wizard: { step: 0, models: {} },
    busy: false,
    enginePoll: null,
    pendingDelete: null,
  };

  /* ---------------- small helpers ---------------- */

  function toast(message, ms = 3600) {
    const el = $("toast");
    el.textContent = message;
    el.hidden = false;
    clearTimeout(toast._timer);
    toast._timer = setTimeout(() => {
      el.hidden = true;
    }, ms);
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

  function autosize(textarea) {
    if (!textarea) return;
    textarea.style.height = "auto";
    textarea.style.height = Math.min(textarea.scrollHeight, 200) + "px";
  }

  /* ---------------- gate (create passcode / unlock) ---------------- */

  function setGateBusy(busy) {
    const btn = $("gateBtn");
    btn.disabled = busy;
    btn.textContent = busy
      ? "One moment…"
      : $("passcodeConfirm").hidden
        ? "Unlock"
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
  }

  function clearGateError() {
    $("gateError").hidden = true;
  }

  function showGate(mode) {
    const creating = mode === "create";
    document.body.classList.add("locked");
    setBackgroundInert(true);
    $("gate").hidden = false;
    $("gateTitle").textContent = creating ? "Create your passcode" : "Unlock Jerry";
    $("gateSub").textContent = creating
      ? "Choose a passcode to protect your conversations on this computer."
      : "Enter your passcode to continue";
    $("passcodeConfirm").hidden = !creating;
    $("gateBtn").textContent = creating ? "Continue" : "Unlock";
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
    const model = MODELS[app.wizard.step];
    const picked = !!app.wizard.models[model.key];
    const btn = $("wizardNext");
    btn.disabled = model.required && !picked;
    btn.textContent =
      app.wizard.step === MODELS.length - 1 ? "Finish setup" : "Continue";
  }

  function renderWizardStep() {
    const model = MODELS[app.wizard.step];
    $("wizardStep").textContent = `Step ${app.wizard.step + 1} of ${MODELS.length}`;
    $("wizardTitle").textContent = model.stepTitle;
    $("wizardSub").textContent = model.stepSub;
    $("wizardModelName").textContent = model.label;
    $("wizardModelDesc").textContent = model.desc;
    $("wizardDot").style.background = model.dot;
    $("skipBtn").hidden = model.required;
    $("wizardError").hidden = true;
    $("pickedFile").hidden = true;

    if (app.wizard.models[model.key]) showPicked(app.wizard.models[model.key]);

    const openDownload = async (url) => {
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
    };

    const link = $("downloadLink");
    link.hidden = false;
    link.onclick = (event) => {
      event.preventDefault();
      openDownload(MODEL_DOWNLOAD_LINKS[model.key]);
    };

    // Gemma also ships a small MTP draft head that makes replies much faster.
    const mtpLink = $("mtpDownloadLink");
    if (model.key === "gemma") {
      mtpLink.hidden = false;
      mtpLink.onclick = (event) => {
        event.preventDefault();
        openDownload(MODEL_DOWNLOAD_LINKS.gemmaMtp);
      };
    } else {
      mtpLink.hidden = true;
    }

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
    if (app.wizard.step < MODELS.length - 1) {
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
    try {
      const snapshot = await invoke("complete_setup");
      $("wizard").hidden = true;
      enterApp(snapshot);
      toast("You're all set. Welcome to Jerry.");
    } catch (error) {
      btn.disabled = false;
      updateWizardNext();
      showWizardError(
        typeof error === "string" ? error : "Jerry couldn't finish setup.",
      );
    }
  }

  async function chooseModelFile() {
    const model = MODELS[app.wizard.step];
    const btn = $("chooseFileBtn");
    btn.disabled = true;
    try {
      const picked = await invoke("pick_model_file", { model: model.key });
      if (picked) {
        app.wizard.models[model.key] = picked.path;
        showPicked(picked.path);
        updateWizardNext();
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
    setTimeout(() => $("input").focus(), 120);
  }

  function showEmpty() {
    app.current = null;
    const empty = $("emptyState");
    $("chatView").hidden = true;
    empty.hidden = false;

    const hasConversations = app.conversations.length > 0;
    empty.innerHTML = "";

    const mark = document.createElement("div");
    mark.className = "mark-lg";
    mark.setAttribute("aria-hidden", "true");
    empty.appendChild(mark);

    const title = document.createElement("h1");
    title.className = "greet";
    title.textContent = hasConversations ? "Hello. I'm Jerry." : "No conversations yet";
    empty.appendChild(title);

    const sub = document.createElement("p");
    sub.className = "sub";
    sub.textContent = hasConversations
      ? "What are we working on today?"
      : "Start a new chat and I'll keep it safe on this computer.";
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
          app.pendingDelete = null;
          renderSidebar();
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

    for (const message of conversation.messages || []) {
      const row = document.createElement("div");
      row.className = "msg-row " + (message.role || "assistant");
      if (message.role === "user") {
        const bubble = document.createElement("div");
        bubble.className = "bubble";
        bubble.textContent = message.content;
        row.appendChild(bubble);
      } else if (message.role === "system") {
        const bubble = document.createElement("div");
        bubble.className = "bubble system-bubble";
        bubble.textContent = message.content;
        row.appendChild(bubble);
      } else {
        const avatar = document.createElement("div");
        avatar.className = "avatar-sm";
        avatar.setAttribute("aria-hidden", "true");
        const bubble = document.createElement("div");
        bubble.className = "bubble";
        bubble.textContent = message.content;
        row.append(avatar, bubble);
      }
      view.appendChild(row);
    }

    const scroller = $("chatScroller");
    scroller.scrollTop = scroller.scrollHeight;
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
    const input = $("input");
    const content = input.value.trim();
    if (!content || app.busy) return;

    app.busy = true;
    try {
      if (!app.current) {
        const conversation = await invoke("new_conversation");
        app.current = conversation;
        upsertSummary(conversation);
      }
      const updated = await invoke("append_message", {
        id: app.current.id,
        role: "user",
        content,
      });
      app.current = updated;
      upsertSummary(updated);
      input.value = "";
      autosize(input);
      setSendReady();
      renderConversation(updated);
      renderSidebar();

      // Get Jerry's reply: real inference inside the app, a preview in the browser.
      if (hasTauri) await streamReply();
      else await simulateReply();
    } catch (error) {
      toast(
        typeof error === "string" ? error : "Jerry couldn't save that message.",
      );
    } finally {
      app.busy = false;
    }
  }

  /* ---------------- replies ---------------- */

  // Adds an empty assistant bubble to the open conversation and returns
  // helpers that stream text into it.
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
    const bubble = row ? row.querySelector(".bubble") : null;
    if (bubble) bubble.classList.add("typing");
    return {
      append(text) {
        if (!bubble) return;
        bubble.classList.remove("typing");
        bubble.textContent = text;
        const scroller = $("chatScroller");
        scroller.scrollTop = scroller.scrollHeight;
      },
      finish() {
        if (bubble) bubble.classList.remove("typing");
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
      app.current = updated;
      upsertSummary(updated);
      renderConversation(updated);
      renderSidebar();
    } catch (error) {
      dropPendingReply();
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
    try {
      for (let upTo = 3; upTo <= reply.length + 2; upTo += 3) {
        await new Promise((resolve) => setTimeout(resolve, 26));
        view.append(reply.slice(0, upTo));
      }
      view.finish();
      const updated = await invoke("append_message", {
        id: conversation.id,
        role: "assistant",
        content: reply,
      });
      app.current = updated;
      upsertSummary(updated);
      renderConversation(updated);
      renderSidebar();
    } catch (error) {
      dropPendingReply();
      toast(typeof error === "string" ? error : "Jerry couldn't get a reply.");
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
      toast(`${model.label} is ready to use.`);
    } catch (error) {
      toast(typeof error === "string" ? error : "Jerry couldn't use that file.");
    }
  }

  function closePopover() {
    const popover = $("popover");
    if (popover.hidden) return;
    $("modelChip").setAttribute("aria-expanded", "false");
    popover.classList.add("closing");
    setTimeout(() => {
      popover.hidden = true;
      popover.classList.remove("closing");
    }, 150);
  }

  function positionPopover() {
    const popover = $("popover");
    const anchor = $("modelChip").getBoundingClientRect();
    const width = popover.offsetWidth || 236;
    const left = Math.min(
      Math.max(12, anchor.left),
      window.innerWidth - width - 12,
    );
    popover.style.left = `${left}px`;
    popover.style.bottom = `${Math.max(12, window.innerHeight - anchor.top + 8)}px`;
  }

  function togglePopover() {
    const popover = $("popover");
    const chip = $("modelChip");
    const expanded = chip.getAttribute("aria-expanded") === "true";
    if (expanded) {
      closePopover();
    } else {
      $("toast").hidden = true;
      chip.setAttribute("aria-expanded", "true");
      popover.hidden = false;
      popover.classList.remove("closing");
      updateModelChip();
      positionPopover();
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

  /* ---------------- wiring ---------------- */

  function wireEvents() {
    $("gateForm").addEventListener("submit", handleGateSubmit);

    $("chooseFileBtn").addEventListener("click", chooseModelFile);
    $("wizardNext").addEventListener("click", advanceWizard);
    $("skipBtn").addEventListener("click", advanceWizard);

    $("newChatBtn").addEventListener("click", createConversation);
    $("composer").addEventListener("submit", handleSend);

    $("input").addEventListener("input", (event) => {
      autosize(event.target);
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
        addModel(model);
        return;
      }
      app.selectedModel = key;
      localStorage.setItem("jerry.model", app.selectedModel);
      updateModelChip();
      closePopover();
    });

    document.addEventListener("click", (event) => {
      const chip = $("modelChip");
      const popover = $("popover");
      if (!chip.contains(event.target) && !popover.contains(event.target)) {
        closePopover();
      }
    });

    document.addEventListener("keydown", async (event) => {
      if (event.ctrlKey && event.shiftKey && event.altKey && event.key.toLowerCase() === "d") {
        event.preventDefault();
        const panel = $("devPanel");
        panel.hidden = !panel.hidden;
        if (!panel.hidden) await renderDevPanel();
        return;
      }
      if (document.body.classList.contains("locked")) return;
      if ($("wizard").hidden === false) return;
      if (event.ctrlKey && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "n") {
        event.preventDefault();
        createConversation();
      }
      if (event.ctrlKey && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "b") {
        event.preventDefault();
        document.body.classList.toggle("side-hidden");
      }
    });
  }

  async function boot() {
    wireEvents();
    try {
      const state = await invoke("get_app_state");
      showGate(state.first_run ? "create" : "unlock");
    } catch (error) {
      showGate("unlock");
      showGateError("Jerry couldn't read its local files. Please restart the app.");
      console.error(error);
    }
  }

  document.addEventListener("DOMContentLoaded", boot);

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
              throw "That passcode doesn't look right. Please try again.";
            }
            return snapshot();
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
          default:
            throw "Unknown mock command: " + command;
        }
      },
    };
  })();
})();
