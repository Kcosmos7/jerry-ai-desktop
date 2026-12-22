/**
 * Audio Analysis for Ambient Animation
 * Provides RMS amplitude detection for audio-reactive visuals
 */

export class AudioAnalyzer {
    constructor(options = {}) {
        this.audioContext = null;
        this.analyser = null;
        this.sourceNode = null;
        this.dataArray = null;
        this.smoothingTimeConstant = options.smoothingTimeConstant || 0.8;
        this.fftSize = options.fftSize || 256;
        this.isActive = false;
        this.onRMSChange = options.onRMSChange || null;
        
        // RMS smoothing
        this.rmsHistory = [];
        this.rmsHistorySize = 5;
        this.currentRMS = 0;
    }
    
    /**
     * Initialize audio context and analyser
     */
    async init() {
        if (this.isActive) return;
        
        try {
            this.audioContext = new (window.AudioContext || window.webkitAudioContext)();
            
            // Resume context if suspended (required by browser autoplay policies)
            if (this.audioContext.state === 'suspended') {
                await this.audioContext.resume();
            }
            
            this.analyser = this.audioContext.createAnalyser();
            this.analyser.fftSize = this.fftSize;
            this.analyser.smoothingTimeConstant = this.smoothingTimeConstant;
            
            this.dataArray = new Uint8Array(this.analyser.frequencyBinCount);
            
            this.isActive = true;
            return true;
        } catch (error) {
            console.warn('Audio context initialization failed:', error);
            this.isActive = false;
            return false;
        }
    }
    
    /**
     * Connect audio source to analyser
     * @param {AudioBufferSourceNode|MediaElementAudioSourceNode} source - Audio source
     */
    connectSource(source) {
        if (!this.isActive || !this.analyser) return false;
        
        try {
            // Disconnect previous source if any
            if (this.sourceNode) {
                try { this.sourceNode.disconnect(); } catch (_) {}
            }
            
            this.sourceNode = source;
            source.connect(this.analyser);
            this.analyser.connect(this.audioContext.destination);
            return true;
        } catch (error) {
            console.warn('Failed to connect audio source:', error);
            return false;
        }
    }
    
    /**
     * Get current RMS amplitude (0-1 normalized)
     */
    getRMS() {
        if (!this.isActive || !this.analyser || !this.dataArray) {
            return 0;
        }
        
        this.analyser.getByteFrequencyData(this.dataArray);
        
        // Compute RMS from frequency bins
        let sum = 0;
        for (let i = 0; i < this.dataArray.length; i++) {
            const val = this.dataArray[i] / 255;  // Normalize to 0-1
            sum += val * val;
        }
        
        const rms = Math.sqrt(sum / this.dataArray.length);
        
        // Smooth with history
        this.rmsHistory.push(rms);
        if (this.rmsHistory.length > this.rmsHistorySize) {
            this.rmsHistory.shift();
        }
        
        // Average recent values
        const avgRMS = this.rmsHistory.reduce((a, b) => a + b, 0) / this.rmsHistory.length;
        this.currentRMS = avgRMS;
        
        // Notify callback
        if (this.onRMSChange) {
            this.onRMSChange(this.currentRMS);
        }
        
        return this.currentRMS;
    }
    
    /**
     * Get current RMS without updating (for polling)
     */
    getCurrentRMS() {
        return this.currentRMS;
    }
    
    /**
     * Start polling loop for continuous RMS updates
     * @param {number} interval - Polling interval in ms (default: ~30fps = 33ms)
     */
    startPolling(interval = 33) {
        if (this.pollInterval) {
            clearInterval(this.pollInterval);
        }
        
        this.pollInterval = setInterval(() => {
            this.getRMS();
        }, interval);
    }
    
    /**
     * Stop polling
     */
    stopPolling() {
        if (this.pollInterval) {
            clearInterval(this.pollInterval);
            this.pollInterval = null;
        }
    }
    
    /**
     * Cleanup
     */
    destroy() {
        this.stopPolling();
        
        if (this.sourceNode) {
            try { this.sourceNode.disconnect(); } catch (_) {}
            this.sourceNode = null;
        }
        
        if (this.analyser) {
            try { this.analyser.disconnect(); } catch (_) {}
            this.analyser = null;
        }
        
        if (this.audioContext && this.audioContext.state !== 'closed') {
            this.audioContext.close().catch(_ => {});
        }
        
        this.audioContext = null;
        this.analyser = null;
        this.dataArray = null;
        this.isActive = false;
    }
}

/**
 * Create audio analyzer for voice playback
 * @param {Object} options - Options
 * @returns {AudioAnalyzer}
 */
export function createVoiceAnalyzer(options = {}) {
    return new AudioAnalyzer({
        smoothingTimeConstant: 0.8,
        fftSize: 256,
        onRMSChange: options.onRMSChange,
        ...options
    });
}

/**
 * Create audio analyzer for ambient background audio
 * @param {Object} options - Options
 * @returns {AudioAnalyzer}
 */
export function createAmbientAnalyzer(options = {}) {
    return new AudioAnalyzer({
        smoothingTimeConstant: 0.9,
        fftSize: 512,
        onRMSChange: options.onRMSChange,
        ...options
    });
}

/**
 * Compute RMS from raw audio buffer (for testing/offline)
 * @param {Float32Array} buffer - Audio samples
 * @returns {number} RMS 0-1
 */
export function computeRMSFromBuffer(buffer) {
    if (!buffer || buffer.length === 0) return 0;
    
    let sum = 0;
    for (let i = 0; i < buffer.length; i++) {
        sum += buffer[i] * buffer[i];
    }
    return Math.sqrt(sum / buffer.length);
}

/**
 * Compute RMS envelope from audio buffer (windowed)
 * @param {Float32Array} buffer - Audio samples
 * @param {number} windowSize - Window size in samples
 * @param {number} hopSize - Hop size in samples
 * @returns {Float32Array} RMS envelope
 */
export function computeRMSEnvelope(buffer, windowSize = 1024, hopSize = 512) {
    if (!buffer || buffer.length < windowSize) {
        return new Float32Array(1).fill(0);
    }
    
    const numWindows = Math.floor((buffer.length - windowSize) / hopSize) + 1;
    const envelope = new Float32Array(numWindows);
    
    for (let i = 0; i < numWindows; i++) {
        const start = i * hopSize;
        const end = Math.min(start + windowSize, buffer.length);
        let sum = 0;
        let count = 0;
        
        for (let j = start; j < end; j++) {
            sum += buffer[j] * buffer[j];
            count++;
        }
        
        envelope[i] = count > 0 ? Math.sqrt(sum / count) : 0;
    }
    
    return envelope;
}

export default AudioAnalyzer;