/**
 * Perlin Noise Implementation for Curl Noise Flow Field
 * Based on Ken Perlin's improved noise algorithm
 * Used for generating organic, flowing vector fields
 */

export class PerlinNoise {
    constructor(seed = 0) {
        // Permutation table
        this.perm = new Uint8Array(512);
        this.permMod12 = new Uint8Array(512);
        
        // Gradient vectors for 3D noise
        this.grad3 = new Float32Array([
            1, 1, 0,  -1, 1, 0,  1, -1, 0,  -1, -1, 0,
            1, 0, 1,  -1, 0, 1,  1, 0, -1,  -1, 0, -1,
            0, 1, 1,  0, -1, 1,  0, 1, -1,  0, -1, -1
        ]);
        
        // Initialize permutation table with seed
        this._initPermutation(seed);
    }
    
    _initPermutation(seed) {
        // Simple seeded random for permutation shuffle
        let random = seed;
        const nextRandom = () => {
            random = (random * 1664525 + 1013904223) >>> 0;
            return random / 0x100000000;
        };
        
        // Initialize permutation array
        for (let i = 0; i < 256; i++) {
            this.perm[i] = i;
        }
        
        // Fisher-Yates shuffle with seeded random
        for (let i = 255; i > 0; i--) {
            const j = Math.floor(nextRandom() * (i + 1));
            [this.perm[i], this.perm[j]] = [this.perm[j], this.perm[i]];
        }
        
        // Duplicate for wrap-around
        for (let i = 0; i < 256; i++) {
            this.perm[i + 256] = this.perm[i];
            this.permMod12[i] = this.perm[i] % 12;
            this.permMod12[i + 256] = this.permMod12[i];
        }
    }
    
    // Fade function for smooth interpolation
    _fade(t) {
        return t * t * t * (t * (t * 6 - 15) + 10);
    }
    
    // Linear interpolation
    _lerp(a, b, t) {
        return a + t * (b - a);
    }
    
    // Gradient dot product
    _grad(hash, x, y, z) {
        const h = hash & 15;
        const u = h < 8 ? x : y;
        const v = h < 4 ? y : (h === 12 || h === 14 ? x : z);
        return ((h & 1) === 0 ? u : -u) + ((h & 2) === 0 ? v : -v);
    }
    
    /**
     * 3D Perlin noise
     * @param {number} x - X coordinate
     * @param {number} y - Y coordinate
     * @param {number} z - Z coordinate
     * @returns {number} Noise value in range [-1, 1]
     */
    noise3D(x, y, z) {
        // Find unit cube containing point
        const X = Math.floor(x) & 255;
        const Y = Math.floor(y) & 255;
        const Z = Math.floor(z) & 255;
        
        // Relative position within cube
        x -= Math.floor(x);
        y -= Math.floor(y);
        z -= Math.floor(z);
        
        // Fade curves
        const u = this._fade(x);
        const v = this._fade(y);
        const w = this._fade(z);
        
        // Hash coordinates of cube corners
        const A = this.perm[X] + Y;
        const AA = this.perm[A] + Z;
        const AB = this.perm[A + 1] + Z;
        const B = this.perm[X + 1] + Y;
        const BA = this.perm[B] + Z;
        const BB = this.perm[B + 1] + Z;
        
        // Gradient dot products at corners
        const g000 = this._grad(this.perm[AA], x, y, z);
        const g100 = this._grad(this.perm[BA], x - 1, y, z);
        const g010 = this._grad(this.perm[AB], x, y - 1, z);
        const g110 = this._grad(this.perm[BB], x - 1, y - 1, z);
        const g001 = this._grad(this.perm[AA + 1], x, y, z - 1);
        const g101 = this._grad(this.perm[BA + 1], x - 1, y, z - 1);
        const g011 = this._grad(this.perm[AB + 1], x, y - 1, z - 1);
        const g111 = this._grad(this.perm[BB + 1], x - 1, y - 1, z - 1);
        
        // Interpolate
        const x1 = this._lerp(g000, g100, u);
        const x2 = this._lerp(g010, g110, u);
        const y1 = this._lerp(x1, x2, v);
        
        const x3 = this._lerp(g001, g101, u);
        const x4 = this._lerp(g011, g111, u);
        const y2 = this._lerp(x3, x4, v);
        
        return this._lerp(y1, y2, w);
    }
    
    /**
     * 2D Perlin noise (optimized)
     */
    noise2D(x, y) {
        return this.noise3D(x, y, 0);
    }
    
    /**
     * Curl noise for flow field generation
     * Returns {x, y} velocity vector at point (x, y, z)
     * 
     * Curl of noise field: ∇ × n = (∂n/∂y - ∂n/∂z, ∂n/∂z - ∂n/∂x, ∂n/∂x - ∂n/∂y)
     * For 2D flow: we use (∂n/∂y, -∂n/∂x) at constant z
     */
    curlNoise2D(x, y, z) {
        const eps = 0.001;
        
        // Partial derivatives using central differences
        const n = this.noise3D(x, y, z);
        const nx = this.noise3D(x + eps, y, z);
        const ny = this.noise3D(x, y + eps, z);
        
        // Curl in 2D: (∂n/∂y, -∂n/∂x)
        return {
            x: (ny - n) / eps,
            y: -(nx - n) / eps
        };
    }
    
    /**
     * 3D curl noise (for 3D flow fields)
     */
    curlNoise3D(x, y, z) {
        const eps = 0.001;
        
        const n = this.noise3D(x, y, z);
        const nx = this.noise3D(x + eps, y, z);
        const ny = this.noise3D(x, y + eps, z);
        const nz = this.noise3D(x, y, z + eps);
        
        return {
            x: (nz - nz) / eps,  // ∂n/∂y - ∂n/∂z
            y: (nx - nx) / eps,  // ∂n/∂z - ∂n/∂x
            z: (ny - ny) / eps   // ∂n/∂x - ∂n/∂y
        };
    }
}

// Default instance for convenience
export const defaultPerlin = new PerlinNoise();

export default PerlinNoise;