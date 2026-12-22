/**
 * Flow Field Implementation using Curl Noise
 * Generates organic, flowing vector fields for particle advection
 */

import { PerlinNoise } from './perlin.js';

export class FlowField {
    constructor(options = {}) {
        this.resolution = options.resolution || 40;  // Grid cell size in CSS pixels
        this.cols = 0;
        this.rows = 0;
        this.width = 0;
        this.height = 0;
        
        // Flow field vectors: [cols * rows * 2] for x, y components
        this.field = new Float32Array(0);
        
        // Noise parameters
        this.perlin = new PerlinNoise(Math.random() * 1000);
        this.time = 0;
        this.zOffset = 0;
        this.speed = 1.0;
        this.scale = 0.01;  // Noise scale factor
        
        // State-specific parameters
        this.stateParams = {
            speed: 1.0,
            scale: 0.01,
            noiseScale: 1.0
        };
    }
    
    /**
     * Initialize or resize the flow field
     */
    resize(width, height) {
        this.width = width;
        this.height = height;
        this.cols = Math.ceil(width / this.resolution);
        this.rows = Math.ceil(height / this.resolution);
        
        // Allocate field array: [cols * rows * 2] for x, y
        const size = this.cols * this.rows * 2;
        if (this.field.length !== size) {
            this.field = new Float32Array(size);
        }
        
        // Recompute field
        this.update(0);
    }
    
    /**
     * Update flow field with current time
     * @param {number} dt - Delta time in seconds
     */
    update(dt) {
        this.time += dt * this.speed * this.stateParams.speed;
        this.zOffset += dt * 0.05 * this.stateParams.speed;
        
        const scale = this.scale * this.stateParams.scale * this.stateParams.noiseScale;
        
        let idx = 0;
        for (let y = 0; y < this.rows; y++) {
            for (let x = 0; x < this.cols; x++) {
                // Sample curl noise at grid position
                const noiseX = x * this.resolution * scale;
                const noiseY = y * this.resolution * scale;
                const noiseZ = this.zOffset;
                
                const curl = this.perlin.curlNoise2D(noiseX, noiseY, noiseZ);
                
                // Store in field array
                this.field[idx] = curl.x * this.stateParams.noiseScale;
                this.field[idx + 1] = curl.y * this.stateParams.noiseScale;
                idx += 2;
            }
        }
    }
    
    /**
     * Get interpolated flow vector at arbitrary position
     * @param {number} x - X position in CSS pixels
     * @param {number} y - Y position in CSS pixels
     * @returns {{x: number, y: number}} Flow vector
     */
    getVector(x, y) {
        if (this.cols === 0 || this.rows === 0) {
            return { x: 0, y: 0 };
        }
        
        // Convert to grid coordinates
        const gx = x / this.resolution;
        const gy = y / this.resolution;
        
        // Clamp to valid range
        const fx = Math.max(0, Math.min(this.cols - 1, gx));
        const fy = Math.max(0, Math.min(this.rows - 1, gy));
        
        // Get integer coordinates
        const x0 = Math.floor(fx);
        const y0 = Math.floor(fy);
        const x1 = Math.min(x0 + 1, this.cols - 1);
        const y1 = Math.min(y0 + 1, this.rows - 1);
        
        // Fractional parts for bilinear interpolation
        const tx = fx - x0;
        const ty = fy - y0;
        
        // Get vectors at four corners
        const idx00 = (y0 * this.cols + x0) * 2;
        const idx10 = (y0 * this.cols + x1) * 2;
        const idx01 = (y1 * this.cols + x0) * 2;
        const idx11 = (y1 * this.cols + x1) * 2;
        
        const v00x = this.field[idx00];
        const v00y = this.field[idx00 + 1];
        const v10x = this.field[idx10];
        const v10y = this.field[idx10 + 1];
        const v01x = this.field[idx01];
        const v01y = this.field[idx01 + 1];
        const v11x = this.field[idx11];
        const v11y = this.field[idx11 + 1];
        
        // Bilinear interpolation
        const ix0 = v00x + (v10x - v00x) * tx;
        const iy0 = v00y + (v10y - v00y) * tx;
        const ix1 = v01x + (v11x - v01x) * tx;
        const iy1 = v01y + (v11y - v01y) * tx;
        
        const vx = ix0 + (ix1 - ix0) * ty;
        const vy = iy0 + (iy1 - iy0) * ty;
        
        return { x: vx, y: vy };
    }
    
    /**
     * Set state-specific parameters
     * @param {Object} params - State parameters
     */
    setStateParams(params) {
        this.stateParams = { ...this.stateParams, ...params };
    }
    
    /**
     * Get field dimensions
     */
    getDimensions() {
        return {
            cols: this.cols,
            rows: this.rows,
            width: this.width,
            height: this.height,
            resolution: this.resolution
        };
    }
    
    /**
     * Reset field (regenerate with new seed)
     */
    reset(seed = Math.random() * 1000) {
        this.perlin = new PerlinNoise(seed);
        this.time = 0;
        this.zOffset = 0;
        this.update(0);
    }
}

export default FlowField;