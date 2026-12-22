/**
 * Ambient Animation State Definitions
 * Visual parameters for each ambient state
 * All values reference design tokens from tokens.css
 */

export const AmbientStates = {
    // Base idle state - slow, organic, ambient
    idle: {
        name: 'idle',
        particleCount: 80,
        flowSpeed: 0.15,
        flowScale: 0.01,
        noiseScale: 1.0,
        palette: ['var(--spec-violet)', 'var(--spec-blue)'],
        colorMode: 'gradient',
        particleSize: { base: 1.5, variation: 0.5 },
        opacity: { base: 0.3, variation: 0.2 },
        trailLength: 0,
        audioReactive: false,
        description: 'Slow organic swirling, ambient baseline'
    },
    
    // Brief reaction to user prompt
    receiving: {
        name: 'receiving',
        particleCount: 100,
        flowSpeed: 0.3,
        flowScale: 0.012,
        noiseScale: 1.2,
        palette: ['var(--spec-coral)', 'var(--spec-coral)', 'var(--spec-yellow)'],
        colorMode: 'pulse',
        particleSize: { base: 2, variation: 0.8 },
        opacity: { base: 0.5, variation: 0.3 },
        trailLength: 3,
        audioReactive: false,
        pulseSpeed: 2.0,
        description: 'Brief visual reaction to prompt, coral pulse'
    },
    
    // Thinking/prefill phase
    thinking: {
        name: 'thinking',
        particleCount: 120,
        flowSpeed: 0.5,
        flowScale: 0.015,
        noiseScale: 1.5,
        palette: ['var(--spec-blue)', 'var(--spec-violet)', 'var(--spec-jade)'],
        colorMode: 'layered',
        particleSize: { base: 2, variation: 1 },
        opacity: { base: 0.4, variation: 0.3 },
        trailLength: 5,
        audioReactive: false,
        layerCount: 3,
        description: 'Pronounced layered movement, clear thinking indication'
    },
    
    // Web search in progress
    searching: {
        name: 'searching',
        particleCount: 100,
        flowSpeed: 0.4,
        flowScale: 0.012,
        noiseScale: 1.3,
        palette: ['var(--spec-yellow)', 'var(--spec-jade)', 'var(--spec-blue)'],
        colorMode: 'radial',
        particleSize: { base: 1.8, variation: 0.7 },
        opacity: { base: 0.45, variation: 0.25 },
        trailLength: 4,
        audioReactive: false,
        pulseSpeed: 1.5,
        radialPulses: true,
        description: 'Distinct searching animation with radial pulses'
    },
    
    // Generating tokens
    generating: {
        name: 'generating',
        particleCount: 150,
        flowSpeed: 0.7,
        flowScale: 0.018,
        noiseScale: 2.0,
        palette: [
            'var(--spec-coral)', 'var(--spec-yellow)', 
            'var(--spec-jade)', 'var(--spec-blue)', 'var(--spec-violet)'
        ],
        colorMode: 'spectrum',
        particleSize: { base: 2.2, variation: 1.2 },
        opacity: { base: 0.5, variation: 0.35 },
        trailLength: 8,
        audioReactive: false,
        spectrumCycle: true,
        description: 'Continuously evolving full spectrum movement'
    },
    
    // Speaking (TTS playback)
    speaking: {
        name: 'speaking',
        particleCount: 150,
        flowSpeed: 1.0,  // Base speed, multiplied by audio amplitude
        flowScale: 0.02,
        noiseScale: 2.5,
        palette: ['var(--spec-coral)', 'var(--spec-yellow)', 'var(--spec-coral)'],
        colorMode: 'amplitude',
        particleSize: { base: 2.5, variation: 1.5 },
        opacity: { base: 0.6, variation: 0.4 },
        trailLength: 10,
        audioReactive: true,
        amplitudeMultiplier: 2.0,
        expansionFactor: 1.5,
        description: 'Responds to audio amplitude, coral warmth'
    },
    
    // Completed - easing back to idle
    completed: {
        name: 'completed',
        particleCount: 80,
        flowSpeed: 0.2,
        flowScale: 0.01,
        noiseScale: 0.8,
        palette: ['var(--spec-violet)', 'var(--spec-blue)'],
        colorMode: 'fade',
        particleSize: { base: 1.5, variation: 0.5 },
        opacity: { base: 0.3, variation: 0.2 },
        trailLength: 0,
        audioReactive: false,
        fadeDuration: 2.0,
        description: 'Gradually settles back to idle'
    },
    
    // Error/Interruption
    error: {
        name: 'error',
        particleCount: 60,
        flowSpeed: 0.1,
        flowScale: 0.008,
        noiseScale: 0.5,
        palette: ['var(--error)', 'var(--spec-coral)'],
        colorMode: 'flash',
        particleSize: { base: 1.2, variation: 0.3 },
        opacity: { base: 0.4, variation: 0.1 },
        trailLength: 0,
        audioReactive: false,
        flashDuration: 1.0,
        description: 'Subtle distinct feedback, not alarming'
    }
};

/**
 * Get state configuration with design token resolution
 * @param {string} stateName - State name
 * @returns {Object} Resolved state configuration
 */
export function getStateConfig(stateName) {
    const config = AmbientStates[stateName] || AmbientStates.idle;
    return { ...config };
}

/**
 * Get all state names
 */
export function getAllStateNames() {
    return Object.keys(AmbientStates);
}

/**
 * Validate state name
 */
export function isValidState(stateName) {
    return stateName in AmbientStates;
}

/**
 * Get valid state transitions
 */
export const ValidTransitions = {
    idle: ['receiving'],
    receiving: ['thinking', 'error'],
    thinking: ['searching', 'generating', 'error'],
    searching: ['thinking', 'error'],
    generating: ['speaking', 'completed', 'error'],
    speaking: ['completed', 'error'],
    completed: ['idle'],
    error: ['idle']
};

/**
 * Check if transition is valid
 */
export function isValidTransition(from, to) {
    const valid = ValidTransitions[from];
    return valid ? valid.includes(to) : false;
}

/**
 * State color palette mapping (CSS custom properties)
 */
export const StatePalettes = {
    idle: ['--spec-violet', '--spec-blue'],
    receiving: ['--spec-coral'],
    thinking: ['--spec-blue', '--spec-violet', '--spec-jade'],
    searching: ['--spec-yellow', '--spec-jade', '--spec-blue'],
    generating: ['--spec-coral', '--spec-yellow', '--spec-jade', '--spec-blue', '--spec-violet'],
    speaking: ['--spec-coral', '--spec-yellow'],
    completed: ['--spec-violet', '--spec-blue'],
    error: ['--error', '--spec-coral']
};

/**
 * Motion token mappings for each state
 */
export const StateMotionTokens = {
    idle: { flowSpeed: '0.15s', transition: 'var(--t-theme)' },
    receiving: { flowSpeed: '0.3s', transition: 'var(--t-hover)' },
    thinking: { flowSpeed: '0.5s', transition: 'var(--t-menu)' },
    searching: { flowSpeed: '0.4s', transition: 'var(--t-menu)' },
    generating: { flowSpeed: '0.7s', transition: 'var(--t-sidebar)' },
    speaking: { flowSpeed: 'var(--t-press)', transition: 'var(--t-press)' },
    completed: { flowSpeed: '0.2s', transition: 'var(--t-theme)' },
    error: { flowSpeed: '0.1s', transition: 'var(--t-hover)' }
};

export default {
    AmbientStates,
    getStateConfig,
    getAllStateNames,
    isValidState,
    ValidTransitions,
    isValidTransition,
    StatePalettes,
    StateMotionTokens
};