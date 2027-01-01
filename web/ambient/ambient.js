/**
 * Jerry Ambient Animation System
 * Main module following the spectrum.js pattern (IIFE, no ES modules)
 * Pure presentation: no invoke calls, pure frontend
 * 
 * API:
 *   window.JerryAmbient.attach(hostElement, options) 
 *     -> { setState, setAudioAmplitude, setIntensity, destroy, getPerformance }
 */

(function () {
  'use strict';

  // ============================================================
  // Perlin Noise (inlined from perlin.js)
  // ============================================================
  function PerlinNoise(seed) {
    this.perm = new Uint8Array(512);
    this.permMod12 = new Uint8Array(512);
    this.grad3 = new Float32Array([
      1, 1, 0,  -1, 1, 0,  1, -1, 0,  -1, -1, 0,
      1, 0, 1,  -1, 0, 1,  1, 0, -1,  -1, 0, -1,
      0, 1, 1,  0, -1, 1,  0, 1, -1,  0, -1, -1
    ]);
    this._initPermutation(seed);
  }

  PerlinNoise.prototype._initPermutation = function(seed) {
    var random = seed;
    var nextRandom = function() {
      random = (random * 1664525 + 1013904223) >>> 0;
      return random / 0x100000000;
    };
    for (var i = 0; i < 256; i++) this.perm[i] = i;
    for (var i = 255; i > 0; i--) {
      var j = Math.floor((random = (random * 1664525 + 1013904223) >>> 0) / 0x100000000 * (i + 1));
      var tmp = this.perm[i]; this.perm[i] = this.perm[j]; this.perm[j] = tmp;
    }
    for (var i = 0; i < 256; i++) {
      this.perm[i + 256] = this.perm[i];
      this.permMod12[i] = this.perm[i] % 12;
      this.permMod12[i + 256] = this.permMod12[i];
    }
  };

  PerlinNoise.prototype._fade = function(t) {
    return t * t * t * (t * (t * 6 - 15) + 10);
  };

  PerlinNoise.prototype._lerp = function(a, b, t) {
    return a + t * (b - a);
  };

  PerlinNoise.prototype._grad = function(hash, x, y, z) {
    var h = hash & 15;
    var u = h < 8 ? x : y;
    var v = h < 4 ? y : (h === 12 || h === 14 ? x : z);
    return ((h & 1) === 0 ? u : -u) + ((h & 2) === 0 ? v : -v);
  };

  PerlinNoise.prototype.noise3D = function(x, y, z) {
    var X = Math.floor(x) & 255;
    var Y = Math.floor(y) & 255;
    var Z = Math.floor(z) & 255;
    x -= Math.floor(x);
    y -= Math.floor(y);
    z -= Math.floor(z);
    var u = this._fade(x);
    var v = this._fade(y);
    var w = this._fade(z);
    var A = this.perm[X] + Y;
    var AA = this.perm[A] + Z;
    var AB = this.perm[A + 1] + Z;
    var B = this.perm[X + 1] + Y;
    var BA = this.perm[B] + Z;
    var BB = this.perm[B + 1] + Z;
    var g000 = this._grad(this.perm[AA], x, y, z);
    var g100 = this._grad(this.perm[BA], x - 1, y, z);
    var g010 = this._grad(this.perm[AB], x, y - 1, z);
    var g110 = this._grad(this.perm[BB], x - 1, y - 1, z);
    var g001 = this._grad(this.perm[AA + 1], x, y, z - 1);
    var g101 = this._grad(this.perm[BA + 1], x - 1, y, z - 1);
    var g011 = this._grad(this.perm[AB + 1], x, y - 1, z - 1);
    var g111 = this._grad(this.perm[BB + 1], x - 1, y - 1, z - 1);
    var x1 = this._lerp(g000, g100, u);
    var x2 = this._lerp(g010, g110, u);
    var y1 = this._lerp(x1, x2, v);
    var x3 = this._lerp(g001, g101, u);
    var x4 = this._lerp(g011, g111, u);
    var y2 = this._lerp(x3, x4, v);
    return this._lerp(y1, y2, w);
  };

  PerlinNoise.prototype.curlNoise2D = function(x, y, z) {
    var eps = 0.001;
    var n = this.noise3D(x, y, z);
    var nx = this.noise3D(x + 0.001, y, z);
    var ny = this.noise3D(x, y + 0.001, z);
    return {
      x: (ny - n) / eps,
      y: -(nx - n) / eps
    };
  };

  // ============================================================
  // Flow Field (inlined from flowfield.js)
  // ============================================================
  function FlowField(options) {
    options = options || {};
    this.resolution = options.resolution || 40;
    this.cols = 0;
    this.rows = 0;
    this.width = 0;
    this.height = 0;
    this.field = new Float32Array(0);
    this.perlin = new PerlinNoise(Math.random() * 1000);
    this.time = 0;
    this.zOffset = 0;
    this.speed = 1.0;
    this.scale = 0.01;
    this.stateParams = { speed: 1.0, scale: 0.01, noiseScale: 1.0 };
  }

  FlowField.prototype.resize = function(width, height) {
    this.width = width;
    this.height = height;
    this.cols = Math.ceil(width / this.resolution);
    this.rows = Math.ceil(height / this.resolution);
    var size = this.cols * this.rows * 2;
    if (this.field.length !== size) this.field = new Float32Array(size);
    this.update(0);
  };

  FlowField.prototype.update = function(dt) {
    this.time += dt * this.speed * this.stateParams.speed;
    this.zOffset += dt * 0.05 * this.stateParams.speed;
    var scale = this.scale * this.stateParams.scale * this.stateParams.noiseScale;
    var idx = 0;
    for (var y = 0; y < this.rows; y++) {
      for (var x = 0; x < this.cols; x++) {
        var noiseX = x * this.resolution * scale;
        var noiseY = y * this.resolution * scale;
        var noiseZ = this.zOffset;
        var curl = this.perlin.curlNoise2D(noiseX, noiseY, noiseZ);
        this.field[idx] = curl.x * this.stateParams.noiseScale;
        this.field[idx + 1] = curl.y * this.stateParams.noiseScale;
        idx += 2;
      }
    }
  };

  FlowField.prototype.getVector = function(x, y) {
    if (this.cols === 0 || this.rows === 0) return { x: 0, y: 0 };
    var gx = x / this.resolution;
    var gy = y / this.resolution;
    var fx = Math.max(0, Math.min(this.cols - 1, gx));
    var fy = Math.max(0, Math.min(this.rows - 1, gy));
    var x0 = Math.floor(fx);
    var y0 = Math.floor(fy);
    var x1 = Math.min(x0 + 1, this.cols - 1);
    var y1 = Math.min(y0 + 1, this.rows - 1);
    var tx = fx - x0;
    var ty = fy - y0;
    var idx00 = (y0 * this.cols + x0) * 2;
    var idx10 = (y0 * this.cols + x1) * 2;
    var idx01 = (y1 * this.cols + x0) * 2;
    var idx11 = (y1 * this.cols + x1) * 2;
    var v00x = this.field[idx00], v00y = this.field[idx00 + 1];
    var v10x = this.field[idx10], v10y = this.field[idx10 + 1];
    var v01x = this.field[idx01], v01y = this.field[idx01 + 1];
    var v11x = this.field[idx11], v11y = this.field[idx11 + 1];
    var ix0 = v00x + (v10x - v00x) * tx;
    var iy0 = v00y + (v10y - v00y) * tx;
    var ix1 = v01x + (v11x - v01x) * tx;
    var iy1 = v01y + (v11y - v01y) * tx;
    return { x: ix0 + (ix1 - ix0) * ty, y: iy0 + (iy1 - iy0) * ty };
  };

  FlowField.prototype.setStateParams = function(params) {
    this.stateParams = Object.assign({}, this.stateParams, params);
  };

  FlowField.prototype.getDimensions = function() {
    return { cols: this.cols, rows: this.rows, width: this.width, height: this.height, resolution: this.resolution };
  };

  FlowField.prototype.reset = function(seed) {
    this.perlin = new PerlinNoise(seed || Math.random() * 1000);
    this.time = 0;
    this.zOffset = 0;
    this.update(0);
  };

  // ============================================================
  // Particle System (inlined from particles.js)
  // ============================================================
  function Particle(x, y, options) {
    options = options || {};
    this.pos = { x: x, y: y };
    this.velocity = { x: 0, y: 0 };
    this.size = options.size || Math.random() * 2 + 1;
    this.baseSize = this.size;
    this.opacity = options.opacity || Math.random() * 0.4 + 0.1;
    this.baseOpacity = this.opacity;
    this.hue = options.hue || Math.random() * 360;
    this.saturation = options.saturation || 60 + Math.random() * 30;
    this.lightness = options.lightness || 40 + Math.random() * 30;
    this.layer = options.layer !== undefined ? options.layer : Math.floor(Math.random() * 3);
    this.life = 1.0;
    this.maxLife = options.maxLife || 1.0;
    this.age = 0;
    this.dead = false;
    this.audioReactive = options.audioReactive !== false;
    this.audioAmplitude = 0;
    this.drag = 0.98;
    this.flowInfluence = 1.0;
    this.trail = [];
    this.maxTrailLength = options.trailLength || 0;
  }

  Particle.prototype.update = function(dt, flowVector, bounds, audioAmplitude) {
    if (this.dead) return;
    this.age += dt;
    this.life = 1 - (this.age / this.maxLife);
    this.audioAmplitude = audioAmplitude || 0;

    if (flowVector) {
      var influence = this.flowInfluence * (1 + this.audioAmplitude * 2);
      this.velocity.x += flowVector.x * influence * dt * 50;
      this.velocity.y += flowVector.y * influence * dt * 50;
    }

    this.velocity.x *= this.drag;
    this.velocity.y *= this.drag;
    this.pos.x += this.velocity.x * dt;
    this.pos.y += this.velocity.y * dt;

    if (this.pos.x < 0) this.pos.x += bounds.width;
    if (this.pos.x > bounds.width) this.pos.x -= bounds.width;
    if (this.pos.y < 0) this.pos.y += bounds.height;
    if (this.pos.y > bounds.height) this.pos.y -= bounds.height;

    this.size = this.baseSize * (0.5 + this.life * 0.5) * (1 + this.audioAmplitude * 0.5);
    this.opacity = this.baseOpacity * this.life * (0.5 + this.audioAmplitude * 0.5);

    if (this.maxTrailLength > 0) {
      this.trail.unshift({ x: this.pos.x, y: this.pos.y, life: this.life });
      if (this.trail.length > this.maxTrailLength) this.trail.pop();
    }
  };

  Particle.prototype.render = function(ctx, dpr) {
    if (this.dead || this.opacity <= 0) return;
    // The context is already scaled to device pixels by _resize's
    // setTransform — multiplying by dpr here as well would draw
    // everything at dpr² (off-canvas on HiDPI displays).
    var x = this.pos.x;
    var y = this.pos.y;
    var size = this.size;

    if (this.trail.length > 1) {
      ctx.beginPath();
      ctx.moveTo(this.trail[0].x, this.trail[0].y);
      for (var i = 1; i < this.trail.length; i++) {
        var t = this.trail[i];
        var alpha = t.life * this.baseOpacity * 0.3 * (1 - i / this.trail.length);
        ctx.strokeStyle = 'hsla(' + this.hue + ', ' + this.saturation + '%, ' + this.lightness + '%, ' + alpha + ')';
        ctx.lineWidth = Math.max(0.5, size * 0.5 * (1 - i / this.trail.length));
        ctx.lineTo(t.x, t.y);
      }
      ctx.stroke();
    }

    ctx.beginPath();
    ctx.arc(x, y, Math.max(0.5, size), 0, Math.PI * 2);
    if (this.audioAmplitude > 0.3) {
      var glowIntensity = this.audioAmplitude * 0.5;
      ctx.shadowColor = 'hsla(' + this.hue + ', ' + this.saturation + '%, ' + this.lightness + '%, ' + glowIntensity + ')';
      ctx.shadowBlur = size * 2 * (1 + this.audioAmplitude);
    }
    ctx.fillStyle = 'hsla(' + this.hue + ', ' + this.saturation + '%, ' + this.lightness + '%, ' + this.opacity + ')';
    ctx.fill();
    ctx.shadowBlur = 0;
    ctx.shadowColor = 'transparent';
  };

  Particle.prototype.shouldRecycle = function() {
    return this.dead || this.life <= 0 || this.opacity <= 0.01;
  };

  Particle.prototype.reset = function(x, y, options) {
    options = options || {};
    this.pos.x = x;
    this.pos.y = y;
    this.velocity = { x: 0, y: 0 };
    this.life = 1.0;
    this.age = 0;
    this.dead = false;
    this.maxLife = options.maxLife || 1.0;
    if (options.hue !== undefined) this.hue = options.hue;
    if (options.size !== undefined) { this.baseSize = options.size; this.size = options.size; }
    if (options.opacity !== undefined) { this.baseOpacity = options.opacity; this.opacity = options.opacity; }
    if (options.layer !== undefined) this.layer = options.layer;
    this.trail = [];
  };

  Particle.prototype.kill = function() {
    this.dead = true;
    this.life = 0;
    this.opacity = 0;
  };

  function ParticlePool(maxParticles, canvasBounds) {
    this.maxParticles = maxParticles;
    this.bounds = canvasBounds;
    this.particles = [];
    this.activeParticles = [];
    this.inactiveParticles = [];
    for (var i = 0; i < maxParticles; i++) {
      var p = new Particle(0, 0);
      p.dead = true;
      this.inactiveParticles.push(p);
      this.particles.push(p);
    }
  }

  ParticlePool.prototype.acquire = function(x, y, options) {
    var particle;
    if (this.inactiveParticles.length > 0) {
      particle = this.inactiveParticles.pop();
      particle.reset(x, y, options);
    } else if (this.activeParticles.length < this.maxParticles) {
      particle = new Particle(x, y, options);
      this.particles.push(particle);
    } else {
      particle = this.activeParticles[0];
      particle.reset(x, y, options);
    }
    this.activeParticles.push(particle);
    return particle;
  };

  ParticlePool.prototype.release = function(particle) {
    var idx = this.activeParticles.indexOf(particle);
    if (idx !== -1) {
      this.activeParticles.splice(idx, 1);
      particle.kill();
      this.inactiveParticles.push(particle);
    }
  };

  ParticlePool.prototype.updateAll = function(dt, flowField, audioAmplitude) {
    var self = this;
    this.activeParticles.forEach(function(particle) {
      var flowVector = flowField.getVector(particle.pos.x, particle.pos.y);
      particle.update(dt, flowVector, self.bounds, audioAmplitude);
    });
    for (var i = self.activeParticles.length - 1; i >= 0; i--) {
      if (self.activeParticles[i].shouldRecycle()) {
        self.release(self.activeParticles[i]);
      }
    }
    // Particles live for a fixed span and then die; keep the
    // population at the level the current state asked for so the
    // animation never thins out to nothing between state changes.
    while (
      this.targetCount !== undefined &&
      this.activeParticles.length < this.targetCount &&
      this.activeParticles.length < this.maxParticles
    ) {
      var x = Math.random() * this.bounds.width;
      var y = Math.random() * this.bounds.height;
      this.acquire(x, y, this.targetOptions || {});
    }
  };

  ParticlePool.prototype.renderAll = function(ctx, dpr) {
    var sorted = this.activeParticles.slice().sort(function(a, b) { return a.layer - b.layer; });
    sorted.forEach(function(p) { p.render(ctx, dpr); });
  };

  Object.defineProperty(ParticlePool.prototype, 'count', {
    get: function() { return this.activeParticles.length; }
  });

  ParticlePool.prototype.setBounds = function(bounds) { this.bounds = bounds; };

  ParticlePool.prototype.setTargetCount = function(count, options) {
    this.targetCount = count;
    this.targetOptions = options;
    var current = this.activeParticles.length;
    if (count > current) {
      for (var i = 0; i < count - current; i++) {
        var x = Math.random() * this.bounds.width;
        var y = Math.random() * this.bounds.height;
        this.acquire(x, y, options);
      }
    } else if (count < current) {
      for (var i = 0; i < current - count; i++) {
        if (this.activeParticles.length > 0) this.release(this.activeParticles[0]);
      }
    }
  };

  ParticlePool.prototype.ensureMinimum = function(count, options) {
    while (this.activeParticles.length < count && this.inactiveParticles.length > 0) {
      var x = Math.random() * this.bounds.width;
      var y = Math.random() * this.bounds.height;
      this.acquire(x, y, options);
    }
  };

  // ============================================================
  // Audio Analyzer (inlined from audio.js)
  // ============================================================
  function AudioAnalyzer(options) {
    options = options || {};
    this.audioContext = null;
    this.analyser = null;
    this.sourceNode = null;
    this.dataArray = null;
    this.smoothingTimeConstant = options.smoothingTimeConstant || 0.8;
    this.fftSize = options.fftSize || 256;
    this.isActive = false;
    this.onRMSChange = options.onRMSChange || null;
    this.rmsHistory = [];
    this.rmsHistorySize = 5;
    this.currentRMS = 0;
  }

  AudioAnalyzer.prototype.init = function() {
    var self = this;
    if (self.isActive) return Promise.resolve(true);
    return new Promise(function(resolve) {
      try {
        self.audioContext = new (window.AudioContext || window.webkitAudioContext)();
        var resume = function() {
          if (self.audioContext.state === 'suspended') {
            // A rejection (context closed, no user gesture yet) must
            // not hang the caller — report "not running" instead.
            self.audioContext.resume().then(function() { resolve(true); }, function() { resolve(false); });
          } else {
            resolve(true);
          }
        };
        resume();
      } catch (error) {
        console.warn('Audio context initialization failed:', error);
        resolve(false);
      }
    });
  };

  AudioAnalyzer.prototype._afterInit = function() {
    if (!this.audioContext) return false;
    this.analyser = this.audioContext.createAnalyser();
    this.analyser.fftSize = this.fftSize;
    this.analyser.smoothingTimeConstant = this.smoothingTimeConstant;
    this.dataArray = new Uint8Array(this.analyser.frequencyBinCount);
    this.isActive = true;
    return true;
  };

  AudioAnalyzer.prototype.connectSource = function(source) {
    if (!this.isActive || !this.analyser) return false;
    try {
      if (this.sourceNode) { try { this.sourceNode.disconnect(); } catch (_) {} }
      this.sourceNode = source;
      source.connect(this.analyser);
      this.analyser.connect(this.audioContext.destination);
      return true;
    } catch (error) {
      console.warn('Failed to connect audio source:', error);
      return false;
    }
  };

  AudioAnalyzer.prototype.getRMS = function() {
    if (!this.isActive || !this.analyser || !this.dataArray) return 0;
    this.analyser.getByteFrequencyData(this.dataArray);
    var sum = 0;
    for (var i = 0; i < this.dataArray.length; i++) {
      var val = this.dataArray[i] / 255;
      sum += val * val;
    }
    var rms = Math.sqrt(sum / this.dataArray.length);
    this.rmsHistory.push(rms);
    if (this.rmsHistory.length > this.rmsHistorySize) this.rmsHistory.shift();
    var avgRMS = this.rmsHistory.reduce(function(a, b) { return a + b; }, 0) / this.rmsHistory.length;
    this.currentRMS = avgRMS;
    if (this.onRMSChange) this.onRMSChange(this.currentRMS);
    return this.currentRMS;
  };

  AudioAnalyzer.prototype.getCurrentRMS = function() { return this.currentRMS; };

  AudioAnalyzer.prototype.startPolling = function(interval) {
    var self = this;
    interval = interval || 33;
    if (this.pollInterval) clearInterval(this.pollInterval);
    this.pollInterval = setInterval(function() { self.getRMS(); }, interval);
  };

  AudioAnalyzer.prototype.stopPolling = function() {
    if (this.pollInterval) { clearInterval(this.pollInterval); this.pollInterval = null; }
  };

  AudioAnalyzer.prototype.destroy = function() {
    this.stopPolling();
    if (this.sourceNode) { try { this.sourceNode.disconnect(); } catch (_) {} this.sourceNode = null; }
    if (this.analyser) { try { this.analyser.disconnect(); } catch (_) {} this.analyser = null; }
    if (this.audioContext && this.audioContext.state !== 'closed') { this.audioContext.close().catch(function(_) {}); }
    this.audioContext = null; this.analyser = null; this.dataArray = null; this.isActive = false;
  };

  function createVoiceAnalyzer(options) {
    options = options || {};
    var analyzer = new AudioAnalyzer({
      smoothingTimeConstant: 0.8,
      fftSize: 256,
      onRMSChange: options.onRMSChange
    });
    return analyzer;
  }

  // ============================================================
  // State Definitions (inlined from states.js)
  // ============================================================
  var AmbientStates = {
    idle: {
      name: 'idle', particleCount: 80, flowSpeed: 0.15, flowScale: 0.01, noiseScale: 1.0,
      palette: ['var(--spec-violet)', 'var(--spec-blue)'], colorMode: 'gradient',
      particleSize: { base: 1.5, variation: 0.5 }, opacity: { base: 0.3, variation: 0.2 },
      trailLength: 0, audioReactive: false, description: 'Slow organic swirling, ambient baseline'
    },
    receiving: {
      name: 'receiving', particleCount: 100, flowSpeed: 0.3, flowScale: 0.012, noiseScale: 1.2,
      palette: ['var(--spec-coral)', 'var(--spec-coral)', 'var(--spec-yellow)'],
      colorMode: 'pulse', particleSize: { base: 2, variation: 0.8 },
      opacity: { base: 0.5, variation: 0.3 }, trailLength: 3, audioReactive: false,
      pulseSpeed: 2.0, description: 'Brief visual reaction to prompt, coral pulse'
    },
    thinking: {
      name: 'thinking', particleCount: 120, flowSpeed: 0.5, flowScale: 0.015, noiseScale: 1.5,
      palette: ['var(--spec-blue)', 'var(--spec-violet)', 'var(--spec-jade)'],
      colorMode: 'layered', particleSize: { base: 2, variation: 1 },
      opacity: { base: 0.4, variation: 0.3 }, trailLength: 5, audioReactive: false,
      layerCount: 3, description: 'Pronounced layered movement, clear thinking indication'
    },
    searching: {
      name: 'searching', particleCount: 100, flowSpeed: 0.4, flowScale: 0.012, noiseScale: 1.3,
      palette: ['var(--spec-yellow)', 'var(--spec-jade)', 'var(--spec-blue)'],
      colorMode: 'radial', particleSize: { base: 1.8, variation: 0.7 },
      opacity: { base: 0.45, variation: 0.25 }, trailLength: 4, audioReactive: false,
      pulseSpeed: 1.5, radialPulses: true,
      description: 'Distinct searching animation with radial pulses'
    },
    generating: {
      name: 'generating', particleCount: 150, flowSpeed: 0.7, flowScale: 0.018, noiseScale: 2.0,
      palette: ['var(--spec-coral)', 'var(--spec-yellow)', 'var(--spec-jade)', 'var(--spec-blue)', 'var(--spec-violet)'],
      colorMode: 'spectrum', particleSize: { base: 2.2, variation: 1.2 },
      opacity: { base: 0.5, variation: 0.35 }, trailLength: 8, audioReactive: false,
      spectrumCycle: true, description: 'Continuously evolving full spectrum movement'
    },
    speaking: {
      name: 'speaking', particleCount: 150, flowSpeed: 1.0, flowScale: 0.02, noiseScale: 2.5,
      palette: ['var(--spec-coral)', 'var(--spec-yellow)', 'var(--spec-coral)'],
      colorMode: 'amplitude', particleSize: { base: 2.5, variation: 1.5 },
      opacity: { base: 0.6, variation: 0.4 }, trailLength: 10, audioReactive: true,
      amplitudeMultiplier: 2.0, expansionFactor: 1.5,
      description: 'Responds to audio amplitude, coral warmth'
    },
    completed: {
      name: 'completed', particleCount: 80, flowSpeed: 0.2, flowScale: 0.01, noiseScale: 0.8,
      palette: ['var(--spec-violet)', 'var(--spec-blue)'], colorMode: 'fade',
      particleSize: { base: 1.5, variation: 0.5 }, opacity: { base: 0.3, variation: 0.2 },
      trailLength: 0, audioReactive: false, fadeDuration: 2.0,
      description: 'Gradually settles back to idle'
    },
    error: {
      name: 'error', particleCount: 60, flowSpeed: 0.1, flowScale: 0.008, noiseScale: 0.5,
      palette: ['var(--error)', 'var(--spec-coral)'], colorMode: 'flash',
      particleSize: { base: 1.2, variation: 0.3 }, opacity: { base: 0.4, variation: 0.1 },
      trailLength: 0, audioReactive: false, flashDuration: 1.0,
      description: 'Subtle distinct feedback, not alarming'
    }
  };

  // Kept in step with app.js's VALID_TRANSITIONS (they diverged once:
  // app.js allowed idle→speaking for the tour's spoken lines since
  // Stage 12 while this table refused it). Stage 16 adds the Voice
  // Agent loop's moves to both: a finished reply goes straight back to
  // listening (follow-up, no wake word), silence/error/stop return to
  // idle, and a reply's first speech can come from thinking or straight
  // from a search — voice never passes through generating.
  var ValidTransitions = {
    idle: ['receiving', 'speaking'],
    receiving: ['thinking', 'searching', 'error', 'idle'],
    thinking: ['searching', 'generating', 'speaking', 'error', 'idle'],
    searching: ['thinking', 'speaking', 'error'],
    generating: ['speaking', 'completed', 'error'],
    speaking: ['completed', 'receiving', 'idle', 'error'],
    completed: ['idle', 'receiving', 'speaking'],
    error: ['idle', 'receiving']
  };

  function isValidState(state) { return state in AmbientStates; }
  function isValidTransition(from, to) { return ValidTransitions[from] ? ValidTransitions[from].indexOf(to) !== -1 : false; }

  function getStateConfig(stateName) { return AmbientStates[stateName] || AmbientStates.idle; }

  function lerp(a, b, t) { return a + (b - a) * t; }

  // ============================================================
  // Main Ambient Controller
  // ============================================================
  function AmbientController(hostElement, options) {
    options = options || {};
    this.host = hostElement;
    this.options = Object.assign({ intensity: 'normal', reducedMotion: false }, options);
    this.host = hostElement;
    this.canvas = null;
    this.ctx = null;
    this.dpr = 1;
    this.bounds = { width: 0, height: 0 };
    this.currentState = 'idle';
    this.targetState = 'idle';
    this.transitionProgress = 1;
    this.transitionDuration = 500;
    this.transitionStartTime = 0;
    this.flowField = null;
    this.particlePool = null;
    this.audioAnalyzer = null;
    this.currentRMS = 0;
    this.animationId = null;
    this.lastFrameTime = 0;
    this.isRunning = false;
    this.isVisible = true;
    this.isDestroyed = false;
    this.frameTimes = [];
    this.maxFrameTimeSamples = 60;
    this.prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    this.stateHistory = [];
    this.maxHistoryLength = 10;
    this.transitionProgress = 1;
    this.transitionDuration = 500;
    this.transitionStartTime = 0;
    this.currentState = 'idle';
    this.targetState = 'idle';
    this.currentRMS = 0;
    this.isRunning = false;
    this.lastFrameTime = 0;
    this.isVisible = true;
    this.isDestroyed = false;
    this.frameTimes = [];
    this.maxFrameTimeSamples = 60;
    this.prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    this.stateHistory = [];
    this.maxHistoryLength = 10;
    this.transitionProgress = 1;
    this.transitionDuration = 500;
    this.transitionStartTime = 0;

    this._initCanvas();
    this._initSystems();
    // _initCanvas sizes the canvas, but the flow field and particle
    // pool only exist after _initSystems — run the full resize once
    // all three are in place.
    this._resize();
    this._setupEventListeners();
    this._startLoop();
  }

  AmbientController.prototype._initCanvas = function() {
    this.canvas = document.createElement('canvas');
    this.canvas.id = 'ambient-canvas';
    this.canvas.style.cssText = 'position:absolute;top:0;left:0;width:100%;height:100%;pointer-events:none;z-index:0;';
    this.ctx = this.canvas.getContext('2d', { alpha: true, desynchronized: true });
    this.host.insertBefore(this.canvas, this.host.firstChild);
    this._resize();
  };

  AmbientController.prototype._initSystems = function() {
    this.flowField = new FlowField({ resolution: 40 });
    this.particlePool = new ParticlePool(this._getMaxParticles(), this.bounds);
    this._ensureParticlesForState(this.currentState);
    this.audioAnalyzer = null;
  };

  AmbientController.prototype._getMaxParticles = function() {
    var base = 150;
    switch (this.options.intensity) {
      case 'subtle': return Math.floor(base * 0.5);
      case 'expressive': return Math.floor(base * 1.5);
      default: return base;
    }
  };

  AmbientController.prototype._getIntensityMultiplier = function() {
    switch (this.options.intensity) {
      case 'subtle': return 0.5;
      case 'expressive': return 1.5;
      default: return 1.0;
    }
  };

  AmbientController.prototype._getParticleOptions = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var palette = config.palette || ['var(--spec-violet)', 'var(--spec-blue)'];
    return {
      hue: this._getHueFromPalette(palette[0]),
      size: (config.particleSize && config.particleSize.base) || 2,
      opacity: (config.opacity && config.opacity.base) || 0.3,
      layer: Math.floor(Math.random() * 3),
      maxLife: 2.0,
      trailLength: config.trailLength || 0,
      audioReactive: config.audioReactive
    };
  };

  AmbientController.prototype._getHueFromPalette = function(cssVar) {
    var hueMap = { '--spec-coral': 10, '--spec-yellow': 50, '--spec-jade': 140, '--spec-blue': 220, '--spec-violet': 260, '--error': 0 };
    return hueMap[cssVar] || 220;
  };

  AmbientController.prototype._setupEventListeners = function() {
    var self = this;
    self.resizeObserver = new ResizeObserver(function() { self._resize(); });
    self.resizeObserver.observe(self.host);
    self.visibilityHandler = function() { self._onVisibilityChange(); };
    document.addEventListener('visibilitychange', self.visibilityHandler);
    self.intersectionObserver = new IntersectionObserver(function(entries) {
      entries.forEach(function(entry) {
        self.isVisible = entry.isIntersecting;
        self._setRunning(self.isVisible && !self.prefersReducedMotion);
      });
    }, { threshold: 0.01 });
    self.intersectionObserver.observe(self.host);
    self.prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    self.reducedMotionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
    self.reducedMotionHandler = function(e) {
      self.prefersReducedMotion = e.matches;
      self._setRunning(self.isVisible && !self.prefersReducedMotion);
      if (self.prefersReducedMotion) self._renderStaticFrame();
    };
    self.reducedMotionQuery.addEventListener('change', self.reducedMotionHandler);
    self.appStateHandler = function(e) {
      if (e.detail && (e.detail.state in { idle:1, receiving:1, thinking:1, searching:1, generating:1, speaking:1, completed:1, error:1 })) {
        self.setState(e.detail.state);
      }
    };
    window.addEventListener('app:state', self.appStateHandler);
    self.audioAmplitudeHandler = function(e) {
      if (typeof e.detail === 'number') self.setAudioAmplitude(e.detail);
    };
    window.addEventListener('ambient:audio', self.audioAmplitudeHandler);
  };

  AmbientController.prototype._resize = function() {
    var rect = this.host.getBoundingClientRect();
    this.bounds = { width: rect.width, height: rect.height };
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.canvas.width = rect.width * this.dpr;
    this.canvas.height = rect.height * this.dpr;
    this.canvas.style.width = rect.width + 'px';
    this.canvas.style.height = rect.height + 'px';
    this.ctx.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    // The first resize runs from _initCanvas, before the systems
    // exist; the constructor re-runs this once they're constructed.
    if (this.flowField) this.flowField.resize(rect.width, rect.height);
    if (this.particlePool) {
      this.particlePool.setBounds(this.bounds);
      this._ensureParticlesForState(this.currentState);
    }
  };

  AmbientController.prototype._ensureParticlesForState = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var targetCount = Math.floor(config.particleCount * this._getIntensityMultiplier());
    this.particlePool.setTargetCount(targetCount, this._getParticleOptions(stateName));
  };

  AmbientController.prototype._getMaxParticles = function() {
    var base = 150;
    switch (this.options.intensity) {
      case 'subtle': return Math.floor(150 * 0.5);
      case 'expressive': return Math.floor(150 * 1.5);
      default: return 150;
    }
  };

  AmbientController.prototype._getIntensityMultiplier = function() {
    switch (this.options.intensity) {
      case 'subtle': return 0.5;
      case 'expressive': return 1.5;
      default: return 1.0;
    }
  };

  AmbientController.prototype._getParticleOptions = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var palette = config.palette || ['var(--spec-violet)', 'var(--spec-blue)'];
    return {
      hue: this._getHueFromPalette(palette[0]),
      size: (config.particleSize && config.particleSize.base) || 2,
      opacity: (config.opacity && config.opacity.base) || 0.3,
      layer: Math.floor(Math.random() * 3),
      maxLife: 2.0,
      trailLength: config.trailLength || 0,
      audioReactive: config.audioReactive
    };
  };

  AmbientController.prototype._getHueFromPalette = function(cssVar) {
    var hueMap = { '--spec-coral': 10, '--spec-yellow': 50, '--spec-jade': 140, '--spec-blue': 220, '--spec-violet': 260, '--error': 0 };
    return hueMap[cssVar] || 220;
  };

  AmbientController.prototype._setupEventListeners = function() {
    var self = this;
    self.resizeObserver = new ResizeObserver(function() { self._resize(); });
    self.resizeObserver.observe(self.host);
    self.visibilityHandler = function() { self._onVisibilityChange(); };
    document.addEventListener('visibilitychange', self.visibilityHandler);
    self.intersectionObserver = new IntersectionObserver(function(entries) {
      entries.forEach(function(entry) {
        self.isVisible = entry.isIntersecting;
        self._setRunning(self.isVisible && !self.prefersReducedMotion);
      });
    }, { threshold: 0.01 });
    self.intersectionObserver.observe(self.host);
    self.prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    self.reducedMotionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
    self.reducedMotionHandler = function(e) {
      self.prefersReducedMotion = e.matches;
      self._setRunning(self.isVisible && !self.prefersReducedMotion);
      if (self.prefersReducedMotion) self._renderStaticFrame();
    };
    self.reducedMotionQuery.addEventListener('change', self.reducedMotionHandler);
    self.appStateHandler = function(e) {
      if (e.detail && (e.detail.state in { idle:1, receiving:1, thinking:1, searching:1, generating:1, speaking:1, completed:1, error:1 })) {
        self.setState(e.detail.state);
      }
    };
    window.addEventListener('app:state', self.appStateHandler);
    self.audioAmplitudeHandler = function(e) {
      if (typeof e.detail === 'number') self.setAudioAmplitude(e.detail);
    };
    window.addEventListener('ambient:audio', self.audioAmplitudeHandler);
  };

  AmbientController.prototype._resize = function() {
    var rect = this.host.getBoundingClientRect();
    this.bounds = { width: rect.width, height: rect.height };
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.canvas.width = rect.width * this.dpr;
    this.canvas.height = rect.height * this.dpr;
    this.canvas.style.width = rect.width + 'px';
    this.canvas.style.height = rect.height + 'px';
    this.ctx.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    // The first resize runs from _initCanvas, before the systems
    // exist; the constructor re-runs this once they're constructed.
    if (this.flowField) this.flowField.resize(rect.width, rect.height);
    if (this.particlePool) {
      this.particlePool.setBounds(this.bounds);
      this._ensureParticlesForState(this.currentState);
    }
  };

  AmbientController.prototype._ensureParticlesForState = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var targetCount = Math.floor(config.particleCount * this._getIntensityMultiplier());
    this.particlePool.setTargetCount(targetCount, this._getParticleOptions(stateName));
  };

  AmbientController.prototype._getMaxParticles = function() {
    var base = 150;
    switch (this.options.intensity) {
      case 'subtle': return Math.floor(base * 0.5);
      case 'expressive': return Math.floor(base * 1.5);
      default: return base;
    }
  };

  AmbientController.prototype._getIntensityMultiplier = function() {
    switch (this.options.intensity) {
      case 'subtle': return 0.5;
      case 'expressive': return 1.5;
      default: return 1.0;
    }
  };

  AmbientController.prototype._getParticleOptions = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var palette = config.palette || ['var(--spec-violet)', 'var(--spec-blue)'];
    return {
      hue: this._getHueFromPalette(palette[0]),
      size: (config.particleSize && config.particleSize.base) || 2,
      opacity: (config.opacity && config.opacity.base) || 0.3,
      layer: Math.floor(Math.random() * 3),
      maxLife: 2.0,
      trailLength: config.trailLength || 0,
      audioReactive: config.audioReactive
    };
  };

  AmbientController.prototype._getHueFromPalette = function(cssVar) {
    var hueMap = { '--spec-coral': 10, '--spec-yellow': 50, '--spec-jade': 140, '--spec-blue': 220, '--spec-violet': 260, '--error': 0 };
    return hueMap[cssVar] || 220;
  };

  AmbientController.prototype._setupEventListeners = function() {
    var self = this;
    self.resizeObserver = new ResizeObserver(function() { self._resize(); });
    self.resizeObserver.observe(self.host);
    self.visibilityHandler = function() { self._onVisibilityChange(); };
    document.addEventListener('visibilitychange', self.visibilityHandler);
    self.intersectionObserver = new IntersectionObserver(function(entries) {
      entries.forEach(function(entry) {
        self.isVisible = entry.isIntersecting;
        self._setRunning(self.isVisible && !self.prefersReducedMotion);
      });
    }, { threshold: 0.01 });
    self.intersectionObserver.observe(self.host);
    self.prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    self.reducedMotionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
    self.reducedMotionHandler = function(e) {
      self.prefersReducedMotion = e.matches;
      self._setRunning(self.isVisible && !self.prefersReducedMotion);
      if (self.prefersReducedMotion) self._renderStaticFrame();
    };
    self.reducedMotionQuery.addEventListener('change', self.reducedMotionHandler);
    self.appStateHandler = function(e) {
      if (e.detail && (e.detail.state in { idle:1, receiving:1, thinking:1, searching:1, generating:1, speaking:1, completed:1, error:1 })) {
        self.setState(e.detail.state);
      }
    };
    window.addEventListener('app:state', self.appStateHandler);
    self.audioAmplitudeHandler = function(e) {
      if (typeof e.detail === 'number') self.setAudioAmplitude(e.detail);
    };
    window.addEventListener('ambient:audio', self.audioAmplitudeHandler);
  };

  AmbientController.prototype._resize = function() {
    var rect = this.host.getBoundingClientRect();
    this.bounds = { width: rect.width, height: rect.height };
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.canvas.width = rect.width * this.dpr;
    this.canvas.height = rect.height * this.dpr;
    this.canvas.style.width = rect.width + 'px';
    this.canvas.style.height = rect.height + 'px';
    this.ctx.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    // The first resize runs from _initCanvas, before the systems
    // exist; the constructor re-runs this once they're constructed.
    if (this.flowField) this.flowField.resize(rect.width, rect.height);
    if (this.particlePool) {
      this.particlePool.setBounds(this.bounds);
      this._ensureParticlesForState(this.currentState);
    }
  };

  AmbientController.prototype._ensureParticlesForState = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var targetCount = Math.floor(config.particleCount * this._getIntensityMultiplier());
    this.particlePool.setTargetCount(targetCount, this._getParticleOptions(stateName));
  };

  AmbientController.prototype._getMaxParticles = function() {
    var base = 150;
    switch (this.options.intensity) {
      case 'subtle': return Math.floor(base * 0.5);
      case 'expressive': return Math.floor(base * 1.5);
      default: return base;
    }
  };

  AmbientController.prototype._getIntensityMultiplier = function() {
    switch (this.options.intensity) {
      case 'subtle': return 0.5;
      case 'expressive': return 1.5;
      default: return 1.0;
    }
  };

  AmbientController.prototype._getParticleOptions = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var palette = config.palette || ['var(--spec-violet)', 'var(--spec-blue)'];
    return {
      hue: this._getHueFromPalette(palette[0]),
      size: (config.particleSize && config.particleSize.base) || 2,
      opacity: (config.opacity && config.opacity.base) || 0.3,
      layer: Math.floor(Math.random() * 3),
      maxLife: 2.0,
      trailLength: config.trailLength || 0,
      audioReactive: config.audioReactive
    };
  };

  AmbientController.prototype._getHueFromPalette = function(cssVar) {
    var hueMap = { '--spec-coral': 10, '--spec-yellow': 50, '--spec-jade': 140, '--spec-blue': 220, '--spec-violet': 260, '--error': 0 };
    return hueMap[cssVar] || 220;
  };

  AmbientController.prototype._setupEventListeners = function() {
    var self = this;
    self.resizeObserver = new ResizeObserver(function() { self._resize(); });
    self.resizeObserver.observe(self.host);
    self.visibilityHandler = function() { self._onVisibilityChange(); };
    document.addEventListener('visibilitychange', self.visibilityHandler);
    self.intersectionObserver = new IntersectionObserver(function(entries) {
      entries.forEach(function(entry) {
        self.isVisible = entry.isIntersecting;
        self._setRunning(self.isVisible && !self.prefersReducedMotion);
      });
    }, { threshold: 0.01 });
    self.intersectionObserver.observe(self.host);
    self.prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    self.reducedMotionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
    self.reducedMotionHandler = function(e) {
      self.prefersReducedMotion = e.matches;
      self._setRunning(self.isVisible && !self.prefersReducedMotion);
      if (self.prefersReducedMotion) self._renderStaticFrame();
    };
    self.reducedMotionQuery.addEventListener('change', self.reducedMotionHandler);
    self.appStateHandler = function(e) {
      if (e.detail && (e.detail.state in { idle:1, receiving:1, thinking:1, searching:1, generating:1, speaking:1, completed:1, error:1 })) {
        self.setState(e.detail.state);
      }
    };
    window.addEventListener('app:state', self.appStateHandler);
    self.audioAmplitudeHandler = function(e) {
      if (typeof e.detail === 'number') self.setAudioAmplitude(e.detail);
    };
    window.addEventListener('ambient:audio', self.audioAmplitudeHandler);
  };

  AmbientController.prototype._resize = function() {
    var rect = this.host.getBoundingClientRect();
    this.bounds = { width: rect.width, height: rect.height };
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.canvas.width = rect.width * this.dpr;
    this.canvas.height = rect.height * this.dpr;
    this.canvas.style.width = rect.width + 'px';
    this.canvas.style.height = rect.height + 'px';
    this.ctx.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    // The first resize runs from _initCanvas, before the systems
    // exist; the constructor re-runs this once they're constructed.
    if (this.flowField) this.flowField.resize(rect.width, rect.height);
    if (this.particlePool) {
      this.particlePool.setBounds(this.bounds);
      this._ensureParticlesForState(this.currentState);
    }
  };

  AmbientController.prototype._ensureParticlesForState = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var targetCount = Math.floor(config.particleCount * this._getIntensityMultiplier());
    this.particlePool.setTargetCount(targetCount, this._getParticleOptions(stateName));
  };

  AmbientController.prototype._getMaxParticles = function() {
    var base = 150;
    switch (this.options.intensity) {
      case 'subtle': return Math.floor(base * 0.5);
      case 'expressive': return Math.floor(base * 1.5);
      default: return base;
    }
  };

  AmbientController.prototype._getIntensityMultiplier = function() {
    switch (this.options.intensity) {
      case 'subtle': return 0.5;
      case 'expressive': return 1.5;
      default: return 1.0;
    }
  };

  AmbientController.prototype._getParticleOptions = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var palette = config.palette || ['var(--spec-violet)', 'var(--spec-blue)'];
    return {
      hue: this._getHueFromPalette(palette[0]),
      size: (config.particleSize && config.particleSize.base) || 2,
      opacity: (config.opacity && config.opacity.base) || 0.3,
      layer: Math.floor(Math.random() * 3),
      maxLife: 2.0,
      trailLength: config.trailLength || 0,
      audioReactive: config.audioReactive
    };
  };

  AmbientController.prototype._getHueFromPalette = function(cssVar) {
    var hueMap = { '--spec-coral': 10, '--spec-yellow': 50, '--spec-jade': 140, '--spec-blue': 220, '--spec-violet': 260, '--error': 0 };
    return hueMap[cssVar] || 220;
  };

  AmbientController.prototype._setupEventListeners = function() {
    var self = this;
    self.resizeObserver = new ResizeObserver(function() { self._resize(); });
    self.resizeObserver.observe(self.host);
    self.visibilityHandler = function() { self._onVisibilityChange(); };
    document.addEventListener('visibilitychange', self.visibilityHandler);
    self.intersectionObserver = new IntersectionObserver(function(entries) {
      entries.forEach(function(entry) {
        self.isVisible = entry.isIntersecting;
        self._setRunning(self.isVisible && !self.prefersReducedMotion);
      });
    }, { threshold: 0.01 });
    self.intersectionObserver.observe(self.host);
    self.prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    self.reducedMotionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
    self.reducedMotionHandler = function(e) {
      self.prefersReducedMotion = e.matches;
      self._setRunning(self.isVisible && !self.prefersReducedMotion);
      if (self.prefersReducedMotion) self._renderStaticFrame();
    };
    self.reducedMotionQuery.addEventListener('change', self.reducedMotionHandler);
    self.appStateHandler = function(e) {
      if (e.detail && (e.detail.state in { idle:1, receiving:1, thinking:1, searching:1, generating:1, speaking:1, completed:1, error:1 })) {
        self.setState(e.detail.state);
      }
    };
    window.addEventListener('app:state', self.appStateHandler);
    self.audioAmplitudeHandler = function(e) {
      if (typeof e.detail === 'number') self.setAudioAmplitude(e.detail);
    };
    window.addEventListener('ambient:audio', self.audioAmplitudeHandler);
  };

  AmbientController.prototype._resize = function() {
    var rect = this.host.getBoundingClientRect();
    this.bounds = { width: rect.width, height: rect.height };
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.canvas.width = rect.width * this.dpr;
    this.canvas.height = rect.height * this.dpr;
    this.canvas.style.width = rect.width + 'px';
    // NB: this must be style.height — assigning "722.5px" to the
    // height *attribute* parses as NaN and collapses the drawing
    // buffer to 0, leaving the animation invisible.
    this.canvas.style.height = rect.height + 'px';
    this.ctx.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    // The first resize runs from _initCanvas, before the systems
    // exist; the constructor re-runs this once they're constructed.
    if (this.flowField) this.flowField.resize(rect.width, rect.height);
    if (this.particlePool) {
      this.particlePool.setBounds(this.bounds);
      this._ensureParticlesForState(this.currentState);
    }
  };

  AmbientController.prototype._ensureParticlesForState = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var targetCount = Math.floor(config.particleCount * this._getIntensityMultiplier());
    this.particlePool.setTargetCount(targetCount, this._getParticleOptions(stateName));
  };

  AmbientController.prototype._getMaxParticles = function() {
    var base = 150;
    switch (this.options.intensity) {
      case 'subtle': return Math.floor(base * 0.5);
      case 'expressive': return Math.floor(base * 1.5);
      default: return base;
    }
  };

  AmbientController.prototype._getIntensityMultiplier = function() {
    switch (this.options.intensity) {
      case 'subtle': return 0.5;
      case 'expressive': return 1.5;
      default: return 1.0;
    }
  };

  AmbientController.prototype._getParticleOptions = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    var palette = config.palette || ['var(--spec-violet)', 'var(--spec-blue)'];
    return {
      hue: this._getHueFromPalette(palette[0]),
      size: (config.particleSize && config.particleSize.base) || 2,
      opacity: (config.opacity && config.opacity.base) || 0.3,
      layer: Math.floor(Math.random() * 3),
      maxLife: 2.0,
      trailLength: config.trailLength || 0,
      audioReactive: config.audioReactive
    };
  };

  AmbientController.prototype._getHueFromPalette = function(cssVar) {
    var hueMap = { '--spec-coral': 10, '--spec-yellow': 50, '--spec-jade': 140, '--spec-blue': 220, '--spec-violet': 260, '--error': 0 };
    return hueMap[cssVar] || 220;
  };

  AmbientController.prototype._setupEventListeners = function() {
    var self = this;
    self.resizeObserver = new ResizeObserver(function() { self._resize(); });
    self.resizeObserver.observe(self.host);
    self.visibilityHandler = function() { self._onVisibilityChange(); };
    document.addEventListener('visibilitychange', self.visibilityHandler);
    self.intersectionObserver = new IntersectionObserver(function(entries) {
      entries.forEach(function(entry) {
        self.isVisible = entry.isIntersecting;
        self._setRunning(self.isVisible && !self.prefersReducedMotion);
      });
    }, { threshold: 0.01 });
    self.intersectionObserver.observe(self.host);
    self.prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    self.reducedMotionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
    self.reducedMotionHandler = function(e) {
      self.prefersReducedMotion = e.matches;
      self._setRunning(self.isVisible && !self.prefersReducedMotion);
      if (self.prefersReducedMotion) self._renderStaticFrame();
    };
    self.reducedMotionQuery.addEventListener('change', self.reducedMotionHandler);
    self.appStateHandler = function(e) {
      if (e.detail && (e.detail.state in { idle:1, receiving:1, thinking:1, searching:1, generating:1, speaking:1, completed:1, error:1 })) {
        self.setState(e.detail.state);
      }
    };
    window.addEventListener('app:state', self.appStateHandler);
    self.audioAmplitudeHandler = function(e) {
      if (typeof e.detail === 'number') self.setAudioAmplitude(e.detail);
    };
    window.addEventListener('ambient:audio', self.audioAmplitudeHandler);
  };

  AmbientController.prototype.setState = function(state) {
    if (state in AmbientStates === false) {
      console.warn('Invalid ambient state: ' + state);
      return;
    }
    if (state === this.currentState && this.transitionProgress >= 1) return;
    if (!isValidTransition(this.currentState, state)) {
      console.warn('Invalid ambient transition: ' + this.currentState + ' -> ' + state);
    }
    this.targetState = state;
    this.transitionProgress = 0;
    this.transitionStartTime = performance.now();
    this.transitionDuration = this._getTransitionDuration(state);
    this.stateHistory.push({ from: this.currentState, to: state, timestamp: performance.now() });
    if (this.stateHistory.length > this.maxHistoryLength) this.stateHistory.shift();
    var config = AmbientStates[state] || AmbientStates.idle;
    this.flowField.setStateParams({
      speed: config.flowSpeed || 1.0,
      scale: config.flowScale || 0.01,
      noiseScale: config.noiseScale || 1.0
    });
    this._ensureParticlesForState(state);
    this.currentState = state;
  };

  AmbientController.prototype._getTransitionDuration = function(stateName) {
    var config = AmbientStates[stateName] || AmbientStates.idle;
    if (stateName === 'receiving' || stateName === 'error') return 200;
    if (stateName === 'speaking') return 100;
    if (stateName === 'completed') return 2000;
    return 500;
  };

  AmbientController.prototype.setAudioAmplitude = function(rms) {
    this.currentRMS = Math.max(0, Math.min(1, rms));
  };

  AmbientController.prototype.setIntensity = function(intensity) {
    if (['subtle', 'normal', 'expressive'].indexOf(intensity) !== -1) {
      this.options.intensity = intensity;
      this._ensureParticlesForState(this.currentState);
    }
  };

  AmbientController.prototype._loop = function(timestamp) {
    var self = this;
    if (self.isDestroyed) return;
    if (!self.isRunning) {
      self.animationId = requestAnimationFrame(self._loop.bind(self));
      return;
    }
    var dt = self.lastFrameTime ? (timestamp - self.lastFrameTime) / 1000 : 0;
    self.lastFrameTime = timestamp;
    var cappedDt = Math.min(dt, 1/30);
    self._updateTransition(timestamp);
    self.flowField.update(cappedDt);
    self.particlePool.updateAll(cappedDt, self.flowField, self.currentRMS);
    self._render();
    self._recordFrameTime(performance.now() - timestamp);
    self.animationId = requestAnimationFrame(self._loop.bind(self));
  };

  AmbientController.prototype._updateTransition = function(timestamp) {
    if (this.transitionProgress < 1) {
      var elapsed = timestamp - this.transitionStartTime;
      this.transitionProgress = Math.min(1, elapsed / this.transitionDuration);
      if (this.transitionProgress < 1) {
        var fromConfig = AmbientStates[this.currentState] || AmbientStates.idle;
        var toConfig = AmbientStates[this.targetState] || AmbientStates.idle;
        var t = this.transitionProgress;
        this.flowField.setStateParams({
          speed: lerp(fromConfig.flowSpeed || 1, toConfig.flowSpeed || 1, t),
          scale: lerp(fromConfig.flowScale || 0.01, toConfig.flowScale || 0.01, t),
          noiseScale: lerp(fromConfig.noiseScale || 1, toConfig.noiseScale || 1, t)
        });
      }
    }
  };

  AmbientController.prototype._render = function() {
    this.ctx.clearRect(0, 0, this.bounds.width, this.bounds.height);
    this.particlePool.renderAll(this.ctx, this.dpr);
  };

  AmbientController.prototype._renderStaticFrame = function() {
    this.ctx.clearRect(0, 0, this.bounds.width, this.bounds.height);
    this.particlePool.renderAll(this.ctx, this.dpr);
  };

  AmbientController.prototype._onVisibilityChange = function() {
    this._setRunning(!document.hidden && this.isVisible && !this.prefersReducedMotion);
  };

  // Kick off the animation loop (the IntersectionObserver keeps it in
  // step with visibility afterwards). Reduced motion gets one static
  // frame instead of a running loop.
  AmbientController.prototype._startLoop = function() {
    if (this.prefersReducedMotion) {
      this._renderStaticFrame();
      return;
    }
    this._setRunning(this.isVisible && !document.hidden);
  };

  AmbientController.prototype._setRunning = function(running) {
    if (running === this.isRunning) return;
    this.isRunning = running;
    if (running) {
      this.lastFrameTime = 0;
      this._loop(performance.now());
    } else if (this.animationId) {
      cancelAnimationFrame(this.animationId);
      this.animationId = null;
    }
  };

  AmbientController.prototype._recordFrameTime = function(frameTime) {
    this.frameTimes.push(frameTime);
    if (this.frameTimes.length > this.maxFrameTimeSamples) this.frameTimes.shift();
  };

  AmbientController.prototype.getAverageFrameTime = function() {
    if (this.frameTimes.length === 0) return 0;
    var sum = 0;
    for (var i = 0; i < this.frameTimes.length; i++) sum += this.frameTimes[i];
    return sum / this.frameTimes.length;
  };

  AmbientController.prototype.initAudioAnalyzer = function() {
    var self = this;
    if (self.audioAnalyzer) return Promise.resolve(self.audioAnalyzer);
    return new Promise(function(resolve) {
      var analyzer = new AudioAnalyzer({
        onRMSChange: function(rms) { self.setAudioAmplitude(rms); }
      });
      analyzer.init().then(function() { self.audioAnalyzer = analyzer; resolve(analyzer); });
    });
  };

  AmbientController.prototype.connectAudioSource = function(source) {
    if (this.audioAnalyzer) this.audioAnalyzer.connectSource(source);
  };

  AmbientController.prototype.destroy = function() {
    this.isDestroyed = true;
    if (this.animationId) { cancelAnimationFrame(this.animationId); this.animationId = null; }
    if (this.resizeObserver) this.resizeObserver.disconnect();
    if (this.visibilityHandler) document.removeEventListener('visibilitychange', this.visibilityHandler);
    if (this.intersectionObserver) this.intersectionObserver.disconnect();
    if (this.reducedMotionHandler) this.reducedMotionQuery.removeEventListener('change', this.reducedMotionHandler);
    if (this.appStateHandler) window.removeEventListener('app:state', this.appStateHandler);
    if (this.audioAmplitudeHandler) window.removeEventListener('ambient:audio', this.audioAmplitudeHandler);
    if (this.audioAnalyzer) { this.audioAnalyzer.destroy(); this.audioAnalyzer = null; }
    if (this.canvas && this.canvas.parentNode) this.canvas.parentNode.removeChild(this.canvas);
    this.canvas = null; this.ctx = null; this.flowField = null; this.particlePool = null;
  };

  // Public API
  function attachAmbient(hostElement, options) {
    if (!hostElement) throw new Error('Host element required for ambient animation');
    var controller = new AmbientController(hostElement, options);
    return {
      setState: function(state) { controller.setState(state); },
      setAudioAmplitude: function(rms) { controller.setAudioAmplitude(rms); },
      setIntensity: function(intensity) { controller.setIntensity(intensity); },
      initAudio: function() { return controller.initAudioAnalyzer(); },
      connectAudio: function(source) { controller.connectAudioSource(source); },
      getState: function() { return controller.currentState; },
      getPerformance: function() {
        return {
          avgFrameTime: controller.getAverageFrameTime(),
          particleCount: controller.particlePool ? controller.particlePool.count : 0,
          state: controller.currentState,
          fps: controller.getAverageFrameTime() > 0 ? 1000 / controller.getAverageFrameTime() : 0
        };
      },
      destroy: function() { controller.destroy(); }
    };
  }

  // Export
  window.JerryAmbient = { attach: attachAmbient };
})();