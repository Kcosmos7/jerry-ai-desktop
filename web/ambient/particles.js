/**
 * Particle System for Ambient Animation
 * Manages particle lifecycle, physics, and rendering
 */

export class Particle {
    constructor(x, y, options = {}) {
        this.pos = { x, y };
        this.velocity = { x: 0, y: 0 };
        this.baseVelocity = { x: 0, y: 0 };
        
        // Visual properties
        this.size = options.size || Math.random() * 2 + 1;  // 1-3px
        this.baseSize = this.size;
        this.opacity = options.opacity || Math.random() * 0.4 + 0.1;  // 0.1-0.5
        this.baseOpacity = this.opacity;
        
        // Color
        this.hue = options.hue || Math.random() * 360;
        this.saturation = options.saturation || 60 + Math.random() * 30;  // 60-90%
        this.lightness = options.lightness || 40 + Math.random() * 30;  // 40-70%
        
        // Layer for parallax depth (0-2)
        this.layer = options.layer !== undefined ? options.layer : Math.floor(Math.random() * 3);
        
        // Life cycle
        this.life = 1.0;
        this.maxLife = options.maxLife || 1.0;
        this.age = 0;
        this.dead = false;
        
        // Audio reactivity
        this.audioReactive = options.audioReactive !== false;
        this.audioAmplitude = 0;
        
        // Physics
        this.drag = 0.98;
        this.flowInfluence = 1.0;
        
        // Trail
        this.trail = [];
        this.maxTrailLength = options.trailLength || 0;
    }
    
    /**
     * Update particle physics
     * @param {number} dt - Delta time in seconds
     * @param {Object} flowVector - Flow field vector at particle position
     * @param {Object} bounds - Canvas bounds {width, height}
     */
    update(dt, flowVector, bounds, audioAmplitude = 0) {
        if (this.dead) return;
        
        this.age += dt;
        this.life = 1 - (this.age / this.maxLife);
        
        // Audio reactivity
        this.audioAmplitude = audioAmplitude;
        
        // Apply flow field influence
        if (flowVector) {
            const influence = this.flowInfluence * (1 + this.audioAmplitude * 2);
            this.velocity.x += flowVector.x * influence * dt * 50;
            this.velocity.y += flowVector.y * influence * dt * 50;
        }
        
        // Apply drag
        this.velocity.x *= this.drag;
        this.velocity.y *= this.drag;
        
        // Update position
        this.pos.x += this.velocity.x * dt;
        this.pos.y += this.velocity.y * dt;
        
        // Wrap around bounds (toroidal topology)
        if (this.pos.x < 0) this.pos.x += bounds.width;
        if (this.pos.x > bounds.width) this.pos.x -= bounds.width;
        if (this.pos.y < 0) this.pos.y += bounds.height;
        if (this.pos.y > bounds.height) this.pos.y -= bounds.height;
        
        // Update visual properties based on life and audio
        this.size = this.baseSize * (0.5 + this.life * 0.5) * (1 + this.audioAmplitude * 0.5);
        this.opacity = this.baseOpacity * this.life * (0.5 + this.audioAmplitude * 0.5);
        
        // Update trail
        if (this.maxTrailLength > 0) {
            this.trail.unshift({ x: this.pos.x, y: this.pos.y, life: this.life });
            if (this.trail.length > this.maxTrailLength) {
                this.trail.pop();
            }
        }
    }
    
    /**
     * Render particle to canvas context
     * @param {CanvasRenderingContext2D} ctx - Canvas context
     * @param {number} dpr - Device pixel ratio
     */
    render(ctx, dpr = 1) {
        if (this.dead || this.opacity <= 0) return;
        
        const x = this.pos.x * dpr;
        const y = this.pos.y * dpr;
        const size = this.size * dpr;
        
        // Render trail first
        if (this.trail.length > 1) {
            ctx.beginPath();
            ctx.moveTo(this.trail[0].x * dpr, this.trail[0].y * dpr);
            for (let i = 1; i < this.trail.length; i++) {
                const t = this.trail[i];
                const alpha = t.life * this.baseOpacity * 0.3 * (1 - i / this.trail.length);
                ctx.strokeStyle = `hsla(${this.hue}, ${this.saturation}%, ${this.lightness}%, ${alpha})`;
                ctx.lineWidth = Math.max(0.5, size * 0.5 * (1 - i / this.trail.length));
                ctx.lineTo(t.x * dpr, t.y * dpr);
            }
            ctx.stroke();
        }
        
        // Render particle
        ctx.beginPath();
        ctx.arc(x, y, Math.max(0.5, size), 0, Math.PI * 2);
        
        // Glow effect for audio-reactive particles
        if (this.audioAmplitude > 0.3) {
            const glowIntensity = this.audioAmplitude * 0.5;
            ctx.shadowColor = `hsla(${this.hue}, ${this.saturation}%, ${this.lightness}%, ${glowIntensity})`;
            ctx.shadowBlur = size * 2 * (1 + this.audioAmplitude);
        }
        
        ctx.fillStyle = `hsla(${this.hue}, ${this.saturation}%, ${this.lightness}%, ${this.opacity})`;
        ctx.fill();
        
        // Reset shadow
        ctx.shadowBlur = 0;
        ctx.shadowColor = 'transparent';
    }
    
    /**
     * Check if particle should be recycled
     */
    shouldRecycle() {
        return this.dead || this.life <= 0 || this.opacity <= 0.01;
    }
    
    /**
     * Reset particle to new position (recycling)
     */
    reset(x, y, options = {}) {
        this.pos.x = x;
        this.pos.y = y;
        this.velocity = { x: 0, y: 0 };
        this.life = 1.0;
        this.age = 0;
        this.dead = false;
        this.maxLife = options.maxLife || 1.0;
        
        if (options.hue !== undefined) this.hue = options.hue;
        if (options.size !== undefined) {
            this.baseSize = options.size;
            this.size = options.size;
        }
        if (options.opacity !== undefined) {
            this.baseOpacity = options.opacity;
            this.opacity = options.opacity;
        }
        if (options.layer !== undefined) this.layer = options.layer;
        
        this.trail = [];
    }
    
    /**
     * Kill particle
     */
    kill() {
        this.dead = true;
        this.life = 0;
        this.opacity = 0;
    }
}

/**
 * Particle Pool for efficient object reuse
 */
export class ParticlePool {
    constructor(maxParticles, canvasBounds) {
        this.maxParticles = maxParticles;
        this.bounds = canvasBounds;
        this.particles = [];
        this.activeParticles = [];
        this.inactiveParticles = [];
        
        // Pre-allocate particles
        for (let i = 0; i < maxParticles; i++) {
            const p = new Particle(0, 0);
            p.dead = true;
            this.inactiveParticles.push(p);
            this.particles.push(p);
        }
    }
    
    /**
     * Get or create a particle
     */
    acquire(x, y, options = {}) {
        let particle;
        
        if (this.inactiveParticles.length > 0) {
            particle = this.inactiveParticles.pop();
            particle.reset(x, y, options);
        } else if (this.activeParticles.length < this.maxParticles) {
            particle = new Particle(x, y, options);
            this.particles.push(particle);
        } else {
            // Recycle oldest particle
            particle = this.activeParticles[0];
            particle.reset(x, y, options);
        }
        
        this.activeParticles.push(particle);
        return particle;
    }
    
    /**
     * Release particle back to pool
     */
    release(particle) {
        const idx = this.activeParticles.indexOf(particle);
        if (idx !== -1) {
            this.activeParticles.splice(idx, 1);
            particle.kill();
            this.inactiveParticles.push(particle);
        }
    }
    
    /**
     * Update all active particles
     */
    updateAll(dt, flowField, audioAmplitude = 0) {
        this.activeParticles.forEach(particle => {
            const flowVector = flowField.getVector(particle.pos.x, particle.pos.y);
            particle.update(dt, flowVector, this.bounds, audioAmplitude);
        });
        
        // Clean up dead particles
        for (let i = this.activeParticles.length - 1; i >= 0; i--) {
            if (this.activeParticles[i].shouldRecycle()) {
                this.release(this.activeParticles[i]);
            }
        }
    }
    
    /**
     * Render all active particles, sorted by layer
     */
    renderAll(ctx, dpr) {
        // Sort by layer for depth
        const sorted = [...this.activeParticles].sort((a, b) => a.layer - b.layer);
        sorted.forEach(p => p.render(ctx, dpr));
    }
    
    /**
     * Get active particle count
     */
    get count() {
        return this.activeParticles.length;
    }
    
    /**
     * Set bounds
     */
    setBounds(bounds) {
        this.bounds = bounds;
    }
    
    /**
     * Ensure minimum particle count
     */
    ensureMinimum(count, options = {}) {
        while (this.activeParticles.length < count && this.inactiveParticles.length > 0) {
            const x = Math.random() * this.bounds.width;
            const y = Math.random() * this.bounds.height;
            this.acquire(x, y, options);
        }
    }
    
    /**
     * Set target count (add or remove particles)
     */
    setTargetCount(count, options = {}) {
        const current = this.activeParticles.length;
        
        if (count > current) {
            // Add particles
            for (let i = 0; i < count - current; i++) {
                const x = Math.random() * this.bounds.width;
                const y = Math.random() * this.bounds.height;
                this.acquire(x, y, options);
            }
        } else if (count < current) {
            // Remove excess particles (oldest first)
            for (let i = 0; i < current - count; i++) {
                if (this.activeParticles.length > 0) {
                    this.release(this.activeParticles[0]);
                }
            }
        }
    }
}

export default { Particle, ParticlePool };