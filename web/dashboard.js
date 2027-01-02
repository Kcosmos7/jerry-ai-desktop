/* ============================================================
   Jerry — Advanced dashboard (designsystem.md §13 / Appendix B)
   Pure presentation: this module NEVER calls invoke or touches
   the backend. dashboard.css holds the visuals; app.js owns every
   backend call and feeds this module through render(data).

   API (integration seam, owned by app.js):
     window.JerryDashboard.mount(container)
       -> builds the navigation + panel host inside `container`
     window.JerryDashboard.render(data)
       -> repaints the active view from `data`
     window.JerryDashboard.setTab(name)
     window.JerryDashboard.destroy()

   `data` shape (all fields optional; anything absent renders as
   "not measured yet" rather than a guess — no fabricated values):
     {
       model:     { name, configured },
       engine:    { running, starting, backoff },
       stats:     { running, ctx, used, processing,
                    prefill_done, prefill_total,
                    gen_tps, prompt_tps } | null,
       tps:       number | null,   // resolved generation speed
       advanced:  { kv_quant, target_ctx, condense_max_tokens } | null,
       telemetry: { records: [...] } | null,
       lastError: string | null
     }
   telemetry records: { started_at_ms, ttft_ms, duration_ms, ok,
                        error, reply_chars, prompt_tokens,
                        generated_tokens }
   ============================================================ */
(function () {
  'use strict';

  var TABS = [
    { id: 'overview', label: 'Overview' },
    { id: 'performance', label: 'Performance' },
    { id: 'context', label: 'Context' },
    { id: 'runtime', label: 'Runtime' },
    { id: 'diagnostics', label: 'Diagnostics' }
  ];

  var DASH = null; // { root, nav, panel, tab, data }

  /* ---------------- formatting (plain language, no jargon) ------------- */

  function el(tag, className, text) {
    var node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function int(value) {
    return typeof value === 'number' && isFinite(value)
      ? Math.round(value).toLocaleString()
      : null;
  }

  function tps(value) {
    return typeof value === 'number' && isFinite(value) && value > 0
      ? value.toFixed(1) + ' t/s'
      : null;
  }

  function ms(value) {
    if (typeof value !== 'number' || !isFinite(value)) return null;
    if (value < 1000) return Math.round(value) + ' ms';
    return (value / 1000).toFixed(value < 10000 ? 1 : 0) + ' s';
  }

  function pct(used, total) {
    if (!total || used === null || used === undefined) return null;
    return Math.min(100, Math.round((used / total) * 100)) + '%';
  }

  function when(ts) {
    if (typeof ts !== 'number') return null;
    var d = new Date(ts);
    if (isNaN(d.getTime())) return null;
    return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  }

  function kvLabel(kv) {
    if (!kv || kv === 'auto') return 'Auto';
    return kv;
  }

  /* ---------------- shared bits ---------------------------------------- */

  function card(label, value, note) {
    var box = el('div', 'dash-card');
    box.appendChild(el('span', 'dash-card-label', label));
    box.appendChild(el('span', 'dash-card-value', value === null || value === undefined || value === '' ? '—' : value));
    if (note) box.appendChild(el('span', 'dash-card-note', note));
    return box;
  }

  function section(title) {
    var head = el('div', 'dash-section-head');
    head.appendChild(el('h3', 'dash-section-title', title));
    return head;
  }

  function empty(text) {
    return el('p', 'dash-empty', text);
  }

  function row(label, value) {
    var r = el('div', 'dash-row');
    r.appendChild(el('span', 'dash-row-label', label));
    r.appendChild(el('span', 'dash-row-value', value === null || value === undefined || value === '' ? '—' : value));
    return r;
  }

  function statusDot(kind) {
    var span = el('span', 'dash-dot');
    span.setAttribute('data-kind', kind || 'idle');
    return span;
  }

  /* ---------------- views ---------------------------------------------- */

  function viewOverview(data) {
    var wrap = el('div', 'dash-view');
    var grid = el('div', 'dash-grid');

    var model = data.model || {};
    grid.appendChild(card('Active model', model.name || '—',
      model.configured === false ? 'Not set up yet' : null));

    var engine = data.engine || {};
    var engineText = engine.running ? 'Running' : engine.starting ? 'Starting' : 'Stopped';
    var engineCard = card('Engine', engineText,
      engine.running ? 'Ready for messages' : engine.starting ? 'Getting the model ready' : 'Starts with your next message');
    var dot = statusDot(engine.running ? 'ok' : engine.starting ? 'busy' : 'idle');
    engineCard.insertBefore(dot, engineCard.firstChild);
    grid.appendChild(engineCard);

    grid.appendChild(card('Generation speed', tps(data.tps), data.tps ? null : 'No reply sent yet'));

    var stats = data.stats;
    var ctx = stats && stats.ctx ? stats.ctx : 0;
    var used = stats && typeof stats.used === 'number' ? stats.used : null;
    var util = ctx > 0 && used !== null ? pct(used, ctx) : null;
    grid.appendChild(card('Context in use', util,
      ctx > 0 && used !== null ? `${int(used)} of ${int(ctx)} tokens` : 'Starts with your first reply'));

    var records = (data.telemetry && data.telemetry.records) || [];
    var last = records.length ? records[records.length - 1] : null;
    var recent = last
      ? (last.ok ? 'Completed' : 'Failed')
      : null;
    var recentNote = last
      ? (last.ok
        ? `${ms(last.duration_ms)}${last.started_at_ms ? ' · ' + when(last.started_at_ms) : ''}`
        : (last.error || 'Something went wrong'))
      : 'No requests yet';
    grid.appendChild(card('Recent request', recent, recentNote));

    wrap.appendChild(grid);
    return wrap;
  }

  function viewPerformance(data) {
    var wrap = el('div', 'dash-view');
    var records = (data.telemetry && data.telemetry.records) || [];

    var okRecords = records.filter(function (r) { return r && r.ok; });
    var withTtft = records.filter(function (r) { return r && typeof r.ttft_ms === 'number'; });
    var withPrompt = records.filter(function (r) { return r && typeof r.prompt_tokens === 'number'; });
    var withGen = records.filter(function (r) { return r && typeof r.generated_tokens === 'number'; });

    function avg(list, pick) {
      if (!list.length) return null;
      var sum = 0;
      for (var i = 0; i < list.length; i++) sum += pick(list[i]);
      return sum / list.length;
    }

    wrap.appendChild(section('Measured now'));
    var live = el('div', 'dash-grid');
    live.appendChild(card('Generation speed', tps(data.tps), data.tps ? null : 'No reply sent yet'));
    var promptTps = data.stats && data.stats.prompt_tps;
    live.appendChild(card('Reading your message', tps(promptTps),
      promptTps ? 'Tokens read per second' : 'Not measured yet'));
    wrap.appendChild(live);

    wrap.appendChild(section('Across the last ' + (records.length || 0) + ' request' + (records.length === 1 ? '' : 's')));
    var grid = el('div', 'dash-grid');
    grid.appendChild(card('Time to first token',
      ms(avg(withTtft, function (r) { return r.ttft_ms; })),
      withTtft.length ? null : 'Not measured yet'));
    grid.appendChild(card('Request duration',
      ms(avg(okRecords, function (r) { return r.duration_ms; })),
      okRecords.length ? null : 'No completed requests yet'));
    grid.appendChild(card('Prompt tokens read',
      int(avg(withPrompt, function (r) { return r.prompt_tokens; })),
      withPrompt.length ? null : 'Not measured yet'));
    grid.appendChild(card('Reply tokens written',
      int(avg(withGen, function (r) { return r.generated_tokens; })),
      withGen.length ? null : 'Not measured yet'));
    wrap.appendChild(grid);

    wrap.appendChild(section('Request history'));
    if (records.length < 2) {
      wrap.appendChild(empty('A history appears once a few replies have run — every number here is measured, never estimated.'));
    } else {
      historyGraph(records).forEach(function (node) { wrap.appendChild(node); });
    }
    return wrap;
  }

  // Real durations only: one bar per recorded request, height scaled to
  // the slowest one in view. Failed requests are marked, not hidden.
  function historyGraph(records) {
    var recent = records.slice(-30);
    var max = 0;
    recent.forEach(function (r) { if (r.duration_ms > max) max = r.duration_ms; });
    if (max <= 0) max = 1;

    var graph = el('div', 'dash-graph');
    graph.setAttribute('role', 'img');
    graph.setAttribute('aria-label', 'Request durations, oldest to newest');

    recent.forEach(function (r) {
      var bar = el('span', 'dash-graph-bar');
      bar.setAttribute('data-ok', r.ok ? 'true' : 'false');
      bar.style.height = Math.max(4, Math.round((r.duration_ms / max) * 100)) + '%';
      bar.title = `${when(r.started_at_ms) || ''} ${ms(r.duration_ms)}${r.ok ? '' : ' — failed'}`.trim();
      graph.appendChild(bar);
    });

    var legend = el('div', 'dash-graph-legend');
    legend.appendChild(el('span', 'dash-graph-caption', `Slowest ${ms(max)} · newest on the right`));
    return [graph, legend];
  }

  function viewContext(data) {
    var wrap = el('div', 'dash-view');
    var stats = data.stats;
    var advanced = data.advanced || {};
    var engine = data.engine || {};

    var target = advanced.target_ctx || null;
    var effective = stats && stats.ctx ? stats.ctx : null;
    var used = stats && typeof stats.used === 'number' ? stats.used : null;

    wrap.appendChild(section('Conversation capacity'));
    var grid = el('div', 'dash-grid');
    grid.appendChild(card('Your setting', target ? int(target) + ' tokens' : null,
      target ? null : 'Not read yet'));
    grid.appendChild(card('Room the model has', effective ? int(effective) + ' tokens' : null,
      effective ? null : 'Starts with your first reply'));
    grid.appendChild(card('In use', used !== null && effective ? int(used) + ' tokens' : null,
      used !== null && effective ? null : 'Nothing sent yet'));
    grid.appendChild(card('Utilization', effective && used !== null ? pct(used, effective) : null,
      effective && used !== null ? null : 'Nothing sent yet'));
    wrap.appendChild(grid);

    wrap.appendChild(section('Memory'));
    var mem = el('div', 'dash-rows');
    mem.appendChild(row('Cache quality', kvLabel(advanced.kv_quant)));
    wrap.appendChild(mem);

    if (engine.backoff) {
      var warn = el('div', 'dash-warning');
      warn.appendChild(el('span', 'dash-warning-title', 'Room is smaller than your setting'));
      warn.appendChild(el('span', 'dash-warning-body', 'Memory was tight when the model started, so the conversation view was shortened to fit.'));
      wrap.appendChild(warn);
    }
    return wrap;
  }

  function viewRuntime(data) {
    var wrap = el('div', 'dash-view');
    var model = data.model || {};
    var engine = data.engine || {};
    var stats = data.stats;
    var advanced = data.advanced || {};

    wrap.appendChild(section('Engine'));
    var grid = el('div', 'dash-grid');
    grid.appendChild(card('Active model', model.name || '—',
      model.configured === false ? 'Not set up yet' : null));
    grid.appendChild(card('Status', engine.running ? 'Running' : engine.starting ? 'Starting' : 'Stopped'));
    grid.appendChild(card('Startup', engine.running ? 'Ready' : engine.starting ? 'Getting the model ready' : 'Not started yet',
      engine.running ? 'Loaded and answering' : null));
    grid.appendChild(card('Reading a message', stats && stats.processing ? 'Yes' : 'No'));
    wrap.appendChild(grid);

    wrap.appendChild(section('Configuration'));
    var rows = el('div', 'dash-rows');
    rows.appendChild(row('Target context', advanced.target_ctx ? int(advanced.target_ctx) + ' tokens' : '—'));
    rows.appendChild(row('Effective context', stats && stats.ctx ? int(stats.ctx) + ' tokens' : '—'));
    rows.appendChild(row('Cache quality', kvLabel(advanced.kv_quant)));
    rows.appendChild(row('Page-notes budget', advanced.condense_max_tokens ? int(advanced.condense_max_tokens) + ' tokens' : '—'));
    wrap.appendChild(rows);
    return wrap;
  }

  function viewDiagnostics(data) {
    var wrap = el('div', 'dash-view');
    var engine = data.engine || {};
    var records = (data.telemetry && data.telemetry.records) || [];
    var last = records.length ? records[records.length - 1] : null;

    wrap.appendChild(section('Connection'));
    var conn = el('div', 'dash-rows');
    var connValue = engine.running ? 'Connected to the model engine'
      : engine.starting ? 'Connecting — the model is starting'
        : 'Not connected — the engine starts with your next message';
    conn.appendChild(row('State', connValue));
    wrap.appendChild(conn);

    wrap.appendChild(section('Last request'));
    var lastBox = el('div', 'dash-rows');
    if (!last) {
      lastBox.appendChild(row('Status', 'No requests yet'));
    } else {
      lastBox.appendChild(row('Status', last.ok ? 'Completed' : 'Failed'));
      lastBox.appendChild(row('When', when(last.started_at_ms) || '—'));
      lastBox.appendChild(row('Took', ms(last.duration_ms)));
      if (!last.ok && last.error) lastBox.appendChild(row('Reason', last.error));
    }
    wrap.appendChild(lastBox);

    wrap.appendChild(section('Errors seen'));
    var failed = records.filter(function (r) { return r && !r.ok && r.error; });
    if (!failed.length) {
      wrap.appendChild(empty('No errors recorded in this session.'));
    } else {
      var list = el('ul', 'dash-errors');
      var seen = {};
      var shown = 0;
      for (var i = failed.length - 1; i >= 0 && shown < 5; i--) {
        var text = failed[i].error;
        if (seen[text]) continue;
        seen[text] = true;
        shown++;
        var item = el('li', 'dash-error-item');
        item.appendChild(el('span', 'dash-error-time', when(failed[i].started_at_ms) || ''));
        item.appendChild(el('span', 'dash-error-text', text));
        list.appendChild(item);
      }
      wrap.appendChild(list);
    }

    if (data.lastError) {
      var warn = el('div', 'dash-warning');
      warn.appendChild(el('span', 'dash-warning-title', 'Something went wrong'));
      warn.appendChild(el('span', 'dash-warning-body', data.lastError));
      wrap.appendChild(warn);
    }

    wrap.appendChild(section('Raw logs'));
    wrap.appendChild(empty('Developer logs stay behind developer mode (Ctrl+Shift+Alt+D).'));
    return wrap;
  }

  var VIEWS = {
    overview: viewOverview,
    performance: viewPerformance,
    context: viewContext,
    runtime: viewRuntime,
    diagnostics: viewDiagnostics
  };

  /* ---------------- mount / render ------------------------------------- */

  function mount(container) {
    if (!container || container.nodeType !== 1) {
      throw new TypeError('JerryDashboard.mount(container): container must be a DOM Element');
    }
    if (DASH && DASH.root && DASH.root.parentNode === container) return DASH;

    destroy();

    var root = el('div', 'dash');
    var nav = el('div', 'dash-nav');
    nav.setAttribute('role', 'tablist');
    nav.setAttribute('aria-label', 'Dashboard sections');

    var panel = el('div', 'dash-panel');
    panel.setAttribute('role', 'tabpanel');
    panel.setAttribute('tabindex', '0');

    TABS.forEach(function (tab, index) {
      var button = el('button', 'dash-tab', tab.label);
      button.type = 'button';
      button.setAttribute('role', 'tab');
      button.setAttribute('data-tab', tab.id);
      button.setAttribute('aria-selected', index === 0 ? 'true' : 'false');
      button.setAttribute('tabindex', index === 0 ? '0' : '-1');
      button.addEventListener('click', function () { setTab(tab.id); });
      nav.appendChild(button);
    });

    // Left/right arrows move between tabs, as a tablist should.
    nav.addEventListener('keydown', function (event) {
      if (event.key !== 'ArrowRight' && event.key !== 'ArrowLeft') return;
      var ids = TABS.map(function (t) { return t.id; });
      var at = ids.indexOf(DASH.tab);
      var next = event.key === 'ArrowRight'
        ? (at + 1) % ids.length
        : (at - 1 + ids.length) % ids.length;
      event.preventDefault();
      setTab(ids[next]);
      var target = nav.querySelector('[data-tab="' + ids[next] + '"]');
      if (target) target.focus();
    });

    root.appendChild(nav);
    root.appendChild(panel);
    container.appendChild(root);

    DASH = { root: root, nav: nav, panel: panel, tab: TABS[0].id, data: null };
    if (DASH.data) render(DASH.data);
    return DASH;
  }

  function setTab(id) {
    if (!DASH || !VIEWS[id] || DASH.tab === id) {
      if (DASH) paint();
      return;
    }
    DASH.tab = id;
    paint();
  }

  function paint() {
    if (!DASH) return;
    var tabs = DASH.nav.querySelectorAll('.dash-tab');
    for (var i = 0; i < tabs.length; i++) {
      var active = tabs[i].getAttribute('data-tab') === DASH.tab;
      tabs[i].setAttribute('aria-selected', active ? 'true' : 'false');
      tabs[i].setAttribute('tabindex', active ? '0' : '-1');
    }
    var data = DASH.data || {};
    var view = VIEWS[DASH.tab](data);
    DASH.panel.innerHTML = '';
    DASH.panel.appendChild(view);
  }

  function render(data) {
    if (!DASH) return; // not mounted yet — app.js mounts before rendering
    DASH.data = data || {};
    paint();
  }

  function destroy() {
    if (!DASH) return;
    if (DASH.root && DASH.root.parentNode) DASH.root.parentNode.removeChild(DASH.root);
    DASH = null;
  }

  window.JerryDashboard = Object.freeze({
    mount: mount,
    render: render,
    setTab: setTab,
    destroy: destroy
  });
})();
