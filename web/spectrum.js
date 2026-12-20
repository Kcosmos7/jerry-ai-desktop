/* ============================================================
   Jerry — Soft Spectrum (designsystem.md §4 / Appendix B)
   Pure presentation: this module NEVER calls invoke or touches
   the backend. spectrum.css holds the visuals; this file only
   creates the layer, wires state, and honours the performance
   contract (visibility pause, off-screen pause, reduced motion).

   API (integration seam, owned by app.js):
     window.JerrySpectrum.attach(el)
       -> { setState("idle"|"thinking"|"generating"|"completed"|"error"),
            destroy() }
   ============================================================ */
(function () {
  'use strict';

  var STATES = ['idle', 'thinking', 'generating', 'completed', 'error'];

  /* How fast the CSS drift loops run, per state. The loops are
     authored at ~30-46s each; these rates scale them:
       idle      0.35 -> ~90s per cycle: ambient, ignorable
       thinking   0.85 -> clearly alive, still calm
       generating 1.5  -> energetic color migration
       completed  0.35 -> eases back to idle (opacity transitions
                         carry the "gradual" part; a rate change
                         itself is position-preserving, so nothing
                         snaps — there is nothing to tween)
       error      0.3  -> the field goes quiet under the wash */
  var RATES = { idle: 0.35, thinking: 0.85, generating: 1.5, completed: 0.35, error: 0.3 };

  /* One spectrum per host: a second attach() returns the same handle
     instead of stacking duplicate layers. */
  var ATTACHED = new WeakMap();

  function attach(el) {
    if (!el || el.nodeType !== 1) {
      throw new TypeError('JerrySpectrum.attach(el): el must be a DOM Element');
    }
    var existing = ATTACHED.get(el);
    if (existing) return existing;

    var doc = el.ownerDocument || document;
    var win = doc.defaultView || window;

    /* The layer fills the host with `inset: 0`, so the host must be
       positioned (otherwise we would fill some ancestor instead), and
       it must establish a stacking context for the layer's z-index:-1
       to land between the host's background and its content. Both are
       restored on destroy(). */
    var prevPosition = el.style.position;
    if (win.getComputedStyle(el).position === 'static') {
      el.style.position = 'relative'; // layout-neutral: no offsets set
    }
    var prevIsolation = el.style.isolation;
    el.style.isolation = 'isolate';

    /* --- build the layer DOM -------------------------------- */
    var layer = doc.createElement('div');
    layer.className = 'spectrum-layer';
    layer.setAttribute('data-state', 'idle');
    layer.setAttribute('aria-hidden', 'true'); // decorative: never announced

    var flows = [];
    var i;
    for (i = 1; i <= 4; i++) {
      var blob = doc.createElement('div');
      blob.className = 'spectrum-blob b' + i;
      var flow = doc.createElement('div');
      flow.className = 'spectrum-flow';
      blob.appendChild(flow);
      layer.appendChild(blob);
      flows.push(flow);
    }
    var pulse = doc.createElement('div');
    pulse.className = 'spectrum-pulse';
    layer.appendChild(pulse);
    var wash = doc.createElement('div');
    wash.className = 'spectrum-error';
    layer.appendChild(wash);

    el.insertBefore(layer, el.firstChild); // first child: content paints above

    /* --- state ---------------------------------------------- */
    var state = 'idle';
    var destroyed = false;
    var inView = true;

    function applyPause() {
      // Pause the CSS loops while the window is hidden or the host
      // is scrolled out of sight. No rAF exists in this module at
      // all — everything runs on the compositor.
      layer.classList.toggle('is-paused', doc.hidden || !inView);
    }

    function syncSpeed() {
      if (destroyed) return;
      var rate = RATES[state];
      void layer.offsetWidth; // force style resolution: CSS animations
                              // only exist once computed style has run
      for (var a = 0; a < flows.length; a++) {
        if (typeof flows[a].getAnimations !== 'function') continue;
        var anims = flows[a].getAnimations();
        for (var b = 0; b < anims.length; b++) {
          var anim = anims[b];
          if (typeof anim.updatePlaybackRate === 'function') {
            // Rate change without seeking: position is preserved, so
            // speeding up/slowing down never jumps the gradient.
            anim.updatePlaybackRate(rate);
          } else {
            try { anim.playbackRate = rate; } catch (e) { /* pre-WAAPI
              engines keep rate 1; states still differ via opacity,
              transform and the pulse wash */ }
          }
        }
      }
    }

    /* --- visibility wiring ---------------------------------- */
    function onVisibility() {
      applyPause();
      if (!doc.hidden) syncSpeed(); // self-heal: re-apply rates on return
    }
    doc.addEventListener('visibilitychange', onVisibility);

    /* Off-screen pause; also the recovery path for hosts that were
       display:none at attach (fresh animation objects start at rate 1
       when they first render, so re-sync whenever we scroll into
       view). */
    var io = null;
    if (typeof win.IntersectionObserver === 'function') {
      io = new win.IntersectionObserver(function (entries) {
        var last = entries[entries.length - 1];
        inView = last.isIntersecting;
        applyPause();
        if (inView) syncSpeed();
      }, { threshold: 0 });
      io.observe(el);
    }
    applyPause();
    syncSpeed();

    /* --- handle --------------------------------------------- */
    var handle = {
      setState: function (next) {
        // Unknown states are ignored rather than thrown: presentation
        // must never crash the caller. Same-state calls are no-ops
        // (they would also re-trigger the error wash's one-shot).
        if (destroyed || STATES.indexOf(next) === -1 || next === state) return;
        state = next;
        layer.setAttribute('data-state', next);
        syncSpeed();
      },
      destroy: function () {
        if (destroyed) return;
        destroyed = true;
        doc.removeEventListener('visibilitychange', onVisibility);
        if (io) io.disconnect();
        if (layer.parentNode) layer.parentNode.removeChild(layer);
        el.style.position = prevPosition;
        el.style.isolation = prevIsolation;
        ATTACHED.delete(el);
      }
    };

    ATTACHED.set(el, handle);
    return handle;
  }

  window.JerrySpectrum = Object.freeze({ attach: attach });
})();
