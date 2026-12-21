# Jerry — Soft Spectrum: Visual Design System & UI Overhaul

> **Status (Dec 2026):** authoritative visual spec for the UI overhaul. Where this file and older
> visual notes disagree, this file wins. Backend/architecture questions still defer to
> `AGENTS.md`. Implementation happens in stages (see `AGENTS.md` + the task plan); every claim of
> "done" must be backed by `cargo test`, `node --check`, and browser screenshots.

## 0. Design objective

This is a substantial redesign of Jerry AI Desktop.

Do not simply reskin the existing application. Reconsider the layout, hierarchy, navigation,
spacing, components, and interactions.

The goal is a premium desktop application with the emotional comfort of Claude, the expressive
flowing color animation of the Android Gemini app, and its own recognizable identity.

Jerry must feel:

- Welcoming and comfortable.
- Modern, elegant, and precise.
- Minimal without feeling empty.
- Visually expressive without being distracting.
- Exceptionally convenient.
- Powerful when users want advanced functionality.

The visual identity is called **Soft Spectrum**.

Its defining combination is warm neutral surfaces, sophisticated typography, understated
controls, and an original flowing multicolor animation.

Do not copy the exact interface, logos, animations, or branding of Claude, Gemini, or Gradium.

## 1. Color system

Use the following colors as the initial canonical design tokens. Do not casually substitute a
completely different palette.

### Light theme

| Token | Hex | Usage |
|---|---|---|
| Background | `#F7F6F2` | Main application background |
| Sidebar | `#F0EFEA` | Navigation surface |
| Surface | `#FFFFFF` | Inputs, dialogs, elevated areas |
| Surface secondary | `#ECEAE4` | Secondary controls |
| Text primary | `#292824` | Main typography |
| Text secondary | `#595753` | Supporting text |
| Text muted | `#6E6B63` | Metadata and hints |
| Border | `#E6E3DC` | Subtle separators |
| Accent | `#6260AD` | Primary interactive accent |
| Accent hover | `#53519D` | Hover state |
| Accent soft | `#EAE9F6` | Selected and highlighted states |
| Success | `#4A745E` | Successful operations |
| Warning | `#8E6336` | Warnings |
| Error | `#AD4E4E` | Errors |

### Dark theme

| Token | Hex | Usage |
|---|---|---|
| Background | `#191918` | Main application background |
| Sidebar | `#151514` | Navigation surface |
| Surface | `#222220` | Inputs, dialogs |
| Surface secondary | `#2A2926` | Secondary controls |
| Text primary | `#F1EFE9` | Main typography |
| Text secondary | `#AAA79F` | Supporting text |
| Text muted | `#8C8A82` | Metadata |
| Border | `#363530` | Subtle separators |
| Accent | `#A5A1E5` | Primary interactive accent |
| Accent hover | `#B8B4F0` | Hover state |
| Accent soft | `#302F43` | Selected and highlighted states |
| Success | `#83B89A` | Successful operations |
| Warning | `#D7A66D` | Warnings |
| Error | `#E18A8A` | Errors |

### Color usage rules

- The application itself must remain predominantly neutral.
- Purple/periwinkle is the primary UI accent, not the animated spectrum.
- Never use a rainbow gradient on ordinary buttons.
- Avoid excessive purple backgrounds.
- Avoid pure black and pure white as dominant surfaces.
- Use borders sparingly.
- Maintain readable contrast: every text/background pair must reach **WCAG AA 4.5:1** for normal text (the text tiers are a deliberate ladder — roughly 13 / 6 / 4.6 — so a tier may be darkened or lightened but never collapsed into its neighbour), and non-text indicators such as focus rings and status dots need **3:1**. `tokens.css` carries the measured worst-case ratios as comments; re-check them after any palette edit.
- Every interactive component must have hover, focus, pressed, disabled, and selected states.
- Theme switching must update every screen and component consistently.

## 2. Typography

Use a carefully controlled typography system.

**Primary font: Manrope** — navigation, headings, buttons, inputs, labels, general application
UI. It should feel contemporary, approachable, and highly readable.

**Monospace font: IBM Plex Mono** — token counts, generation speeds, context statistics, runtime
information, code blocks, technical diagnostic values. Do not use monospace typography for
ordinary conversation text.

| Element | Size |
|---|---|
| Main screen heading | 25px |
| Section heading | 17px |
| Conversation text | 15px |
| General interface text | 13.5px |
| Supporting labels | 12px |
| Metadata | 11px |
| Technical values | 12px monospace |

### Typography rules

- Normal conversation text should have approximately 1.7 line height.
- Keep assistant responses at a comfortable reading width of approximately 680–760px.
- Headings should be medium weight, not excessively bold.
- Avoid using all-caps text for ordinary UI labels.
- Do not shrink important controls to make the layout fit.
- Bundle fonts locally. Do not use Google Fonts or other runtime font requests.
- Use sensible system fallbacks.

## 3. Shape, spacing and component style

### Geometry

- Standard button height: 38px.
- Compact button height: 30px.
- Primary composer height: approximately 56–90px depending on content.
- Standard input height: 40px.
- Dialog radius: 16px.
- Composer radius: 18px.
- Button radius: 9px.
- Small control radius: 7px.
- Sidebar width: approximately 245px.
- Right metrics sidebar: approximately 250px.

### Visual treatment

Use subtle borders, restrained shadows, and carefully layered surfaces.

Avoid:

- Excessively rounded everything.
- Large stacks of cards.
- Thick borders.
- Strong drop shadows.
- Unnecessary decorative icons.
- Overly dense settings screens.

Use a consistent 4px spacing scale.

## 4. The flowing spectrum — Jerry's signature

This is one of the most important parts of the redesign.

Create an original animated visual identity inspired by the feeling of flowing multicolor light
in Gemini's Android app. Do not recreate Gemini's exact animation.

### Colors

- Coral red: `#EF777D`
- Electric blue: `#6D9FF5`
- Warm yellow: `#EBCB70`
- Jade: `#76B99A`
- Violet transition: `#A39AE5`

Colors must blend naturally.

### Appearance

Imagine a soft, luminous, continuously flowing liquid-light effect. It should:

- Have smooth color transitions.
- Move organically.
- Have no obvious rectangular gradient boundaries.
- Avoid harsh neon colors.
- Feel dimensional and fluid.
- Look beautiful on both light and dark backgrounds.

### Animation states

- **Idle** — very slow movement, low opacity, soft and ambient; should not demand attention.
- **Thinking** — flow becomes more noticeable, slightly increased brightness, more directional.
- **Generating** — more energetic movement, subtle pulsing and color migration; never obscure
  conversation text.
- **Completed** — gradually returns to idle.
- **Error** — brief restrained visual indication, using the error color rather than an
  aggressive red animation.

### Placement

- Use the spectrum as a visual element around the composer or immediately behind/around its
  outer edge.
- It may also appear as a restrained ambient effect in the empty-chat welcome screen.
- Do not put the animation behind every message or across the whole application.

### Performance

- Prefer efficient CSS gradients and animations.
- Canvas is acceptable if it offers a substantial visual improvement.
- Avoid expensive full-screen blur and filter operations.
- Cap device pixel ratio.
- Pause when the window is hidden.
- Respect reduced-motion preferences.
- Do not let animation interfere with typing or scrolling.

The animation should be beautiful, but Jerry must remain responsive on integrated graphics.

## 5. Application structure

Create a three-region desktop workspace:

1. Left navigation sidebar.
2. Central conversation workspace.
3. Optional right metrics sidebar.

The center should receive most of the available width. The right sidebar can be hidden and
shown using a topbar control. At narrow widths, sidebars should become overlays or collapsible
panels rather than crushing the conversation.

The Advanced dashboard is a separate workspace.

## 6. Screen A — Unlock screen

The first screen on subsequent launches.

### Layout

- Full-window warm neutral background.
- Jerry wordmark centered.
- Small subtle spectrum animation.
- Short welcoming text.
- Centered password field.
- Primary unlock button.

### Exact content

- Heading: "Welcome back."
- Supporting text: "Your conversations are waiting."
- Password placeholder: "Enter your passcode"
- Primary button: "Unlock Jerry"
- Below the input: show/hide password control.
- Error: "That passcode didn't work. Try again."

Do not display encryption terminology, technical explanations, or developer information.

## 7. Screen B — First-run setup

Preserve the existing single-step LFM3-VL-2B setup flow. Do not reintroduce an outdated
multi-model onboarding wizard.

### Layout

- Centered setup container, approximately 560px wide.
- Jerry wordmark at the top.
- Progress-free, uncluttered presentation.
- Model name and short explanation.
- File-selection area.
- Download information.
- Footer action.

### Content

- Heading: "Let's get Jerry ready."
- Description: "Choose the AI model Jerry will use to start your conversations."
- Model card name: "LFM3-VL 2B"
- Model card description: "A compact reasoning model to get you started."
- Main action: "Choose model file"
- Secondary link: "Download the model"
- Footer: "Finish setup"

Finish setup stays disabled until a valid model file is selected. Do not show a step counter or
skip button. Preserve existing model validation and file-adoption behavior.

## 8. Screen C — Main chat workspace

The primary application screen.

### Left sidebar

- Top: Jerry wordmark; new chat button with plus icon.
- Middle: "Recent" section label; conversation list; conversation titles; selected conversation
  highlight; hover-revealed more/delete control.
- Bottom: theme control; settings button; advanced workspace entry.

Conversation row behavior:

- Clicking opens the conversation.
- Hover reveals an ellipsis or delete icon.
- Delete uses the existing inline confirmation strip.
- Confirmation actions: "Cancel" and "Delete".
- Show a small toast after successful deletion.

### Topbar

- Left: current conversation title.
- Center or right: model selection chip; model status indicator.
- Right: metrics sidebar toggle; advanced dashboard button; settings gear.

Model chip:

- Model icon or small custom identity indicator.
- Current model name.
- Dropdown chevron.
- Clicking it opens a dropdown above or below the chip as space permits.

Model menu — display the four existing models: LFM3-VL-2B, Gemma 12B QAT, Lunaris 8B,
Ministral 3 3B. Each entry shows: model name, short purpose description,
configured/not-configured state, selected state. Unconfigured models show
"Not set up yet — click to add it". Clicking an unconfigured model opens the existing model
download/setup flow. Do not invent extra models or allow arbitrary catalog additions.

### Main conversation area

- Assistant responses: no bubble, no avatar, readable paragraphs, maximum reading width around
  740px, generous paragraph spacing.
- User responses: right-aligned, subtle neutral bubble, comfortable padding.
- Assistant response actions: copy, regenerate, additional actions menu.
- Reasoning: collapsible "Thinking" section when reasoning content exists; do not
  automatically expand it.
- Streaming: show "Thinking…" before the first token; stream text naturally; avoid jumping
  layout; render Markdown correctly; finalize code fences and lists when generation completes.

### Empty state

- Heading: "What would you like to explore?"
- Supporting text: "Ask Jerry anything. Your conversations stay on this device."
- Show the flowing spectrum subtly behind or around the welcome area.
- Do not clutter the screen with sample prompt cards unless they materially improve usability.

## 9. Screen D — Composer

One of the most important components; it should feel exceptionally polished.

### Structure

A large floating input surface at the bottom of the conversation area. Inside:

- Multiline text input.
- Attachment control if supported.
- Send button.
- Stop button while generating.

Placeholder: "Message Jerry..."

Bottom metadata: selected model, if useful; keyboard shortcut hint.

### Behavior

- Enter sends; Shift+Enter creates a newline.
- Send button disabled when empty.
- Stop button appears while generating.
- Composer retains focus appropriately after sending.
- Long messages expand vertically with a sensible maximum height.
- No unnecessary controls.
- Use the flowing spectrum around the outer edge as a restrained animated accent.

## 10. Screen E — Model download dialog

Preserve the existing download flow and its safeguards.

### Layout

Centered modal with a clear title and description. Content: model name, model description,
download size, available disk space, storage warning when necessary.

### Actions

- "Download model"
- "I already have the file — choose it"
- "Open in browser" as a secondary link.
- "Cancel"

During download: progress bar, percentage, downloaded amount, cancel button.

On completion: clear success state; model becomes selected/configured.

Preserve the Gemma-specific optional MTP download action. Never show a fake progress indicator
or claim completion before the backend reports it.

## 11. Screen F — Metrics sidebar

The optional right-hand sidebar in the normal chat workspace. Keep it understated.

Heading: "Performance"

Display:

- **Model** — selected model name.
- **Speed** — current or average generation speed in tokens per second.
- **Context room** — effective loaded context capacity.
- **Memory in use** — current context usage with a progress indicator.
- **Prompt processing** — progress indicator while the model is reading the prompt.

Use real existing backend metrics. Idle state: "Starts when you send your first message."
Do not invent statistics. Keep this sidebar observational — no runtime configuration controls
inside it.

## 12. Screen G — Advanced settings

Remains a separate settings panel/dialog, accessible through General settings.

Title: "Advanced settings"
Description: "Fine-tune how Jerry uses your computer."

### Section: Conversation capacity

- Slider for target context length.
- Live token readout.
- Short explanation that larger conversations can require more memory.

### Section: Memory quality

Segmented control: Auto, f16, q8_0, q4_0 — with concise explanations in accessible language.

### Footer

- "Reset to recommended"
- "Done"

Preserve existing persistence and engine restart behavior. Do not add speculative controls or
expose every llama.cpp flag.

## 13. Screen H — Advanced dashboard

A new opt-in workspace. It must feel like a coherent professional tool, not a crowded version
of the chat screen.

Provide its own navigation: Overview, Performance, Context, Runtime, Diagnostics.

### Overview

Active model, engine status, generation speed, context utilization, recent request status —
clean metric cards with restrained visual hierarchy.

### Performance

Generation speed, prompt processing speed where measurable, time to first token where
measurable, request duration, token counts, a lightweight historical performance graph if
enough real data exists.

### Context

Target context, effective context, context used, utilization percentage, KV-cache selection,
memory backoff warning if applicable.

### Runtime

Active model, engine running/stopped status, runtime initialization state, relevant runtime
configuration.

### Diagnostics

Connection state, last request status, human-readable error summaries, relevant warnings.

Raw logs and developer diagnostics remain hidden behind the existing developer-mode mechanism.
Do not create fake real-time graphs from fabricated data.

## 14. Screen I — General settings

A compact settings surface for ordinary preferences.

### Appearance

Light, Dark, System.

### Interface

- Show/hide performance sidebar by default.
- Motion preference, where supported.

### Privacy

- Clear explanation that conversations are stored locally.
- Existing passcode-related controls only where supported.

### About Jerry

- Application version.
- License information.
- Project information.

Do not duplicate advanced runtime settings here. Do not introduce cloud accounts, telemetry, or
online services.

## 15. Interaction design

All interactions should feel responsive and intentional.

Suggested timings: button hover 100ms; button press 90ms; menu 140ms; dialog 170ms;
sidebar 180ms; theme transition 180ms. Use easing that feels natural, not bouncy.

### Keyboard

- Ctrl+N: New chat.
- Ctrl+,: Settings.
- Escape: Close dialog/menu where appropriate.
- Enter: Send.
- Shift+Enter: New line.

Preserve existing keyboard shortcuts where they conflict with these suggestions.

Every button must have a working action. Use tooltips for icon-only controls.

## 16. Technical requirements

The existing architecture is authoritative:

- Tauri v2; static HTML; CSS; vanilla JavaScript.
- Existing Rust backend; existing mock backend; existing local inference and streaming;
  existing encrypted conversation storage; existing model download system.

Constraints:

- No React, Vue, or any new frontend framework.
- No runtime CDN dependencies.
- Do not rewrite the backend simply to implement a new visual design.
- Keep the application offline-first.
- Do not weaken or modify encryption.
- Do not change model inference behavior unless an actual bug requires it.
- Use the existing browser preview and Playwright workflow.

## 17. Implementation strategy

Work in stages, but the finished result must be cohesive.

- **Stage 1** — Design tokens, typography, light/dark themes, buttons and inputs, shared
  components.
- **Stage 2** — Main workspace layout, sidebar, topbar, composer, conversation rendering.
- **Stage 3** — Flowing Spectrum animation, state-based animation behavior, performance
  optimization.
- **Stage 4** — Model selection, download dialogs, metrics sidebar.
- **Stage 5** — Advanced settings, Advanced dashboard, General settings.
- **Stage 6** — Responsive behavior, accessibility, keyboard interactions, visual polish,
  regression testing.

Rules:

- Do not stop after creating static mockups. Implement actual functioning screens.
- Take screenshots of each major screen and inspect them.
- Run the existing tests and browser checks.
- Do not claim native desktop verification if only the browser mock was tested.
- Update `AGENTS.md` with new manual verification requirements when appropriate.

## 18. Final acceptance criteria

Jerry should feel like a premium, thoughtfully designed desktop application.

- A first-time user should understand how to use it without reading documentation.
- An experienced user should be able to access detailed performance and runtime information
  without cluttering the normal chat experience.
- The multicolor animation should feel like Jerry's own visual signature.
- The design should remain cohesive across every screen, theme, dialog, and interaction.
- Do not settle for a generic AI dashboard template.
- The goal is not to make Jerry look like another AI application. The goal is to make Jerry
  recognizable.

---

## Appendix A — Implementation decisions (locked with the user, Dec 19 2026)

1. **Grey grain: dropped.** The earlier "grey grain behind the chat area" decision is
   superseded — the flowing spectrum (composer + welcome/unlock areas only) is Jerry's single
   animation identity. The chat area stays clean warm neutral.
2. **Dashboard data: real telemetry only.** Screen H gets a small *additive* Rust telemetry
   layer (per-request time-to-first-token, duration, token counts, a small in-memory history
   ring, last request status/error) — no inference behavior changes, no fabricated numbers.
3. **Navigation:** topbar gear → General settings (Screen I) → "Advanced settings" row opens
   Screen G. The topbar keeps exactly the three controls the spec lists (metrics toggle,
   Advanced dashboard, settings gear). Sidebar bottom: theme control, settings button,
   Advanced workspace entry.
4. **Commits:** one commit per stage (up to 6), tests + screenshots before each commit,
   documentation updated as stages land.

## Appendix B — CSS token contract

All constants live in `web/tokens.css` (loaded before `styles.css`) so colors, fonts,
spacing, and motion timings change in exactly one place. `styles.css` must not contain raw
hex colors or font-family lists — only `var()` references.

### Color variables (light values in `:root`, dark overrides in `[data-theme="dark"]`)

`--bg`, `--sidebar`, `--surface`, `--surface-2`, `--text`, `--text-2`, `--text-muted`,
`--border`, `--accent`, `--accent-hover`, `--accent-soft`, `--success`, `--warning`, `--error`,
plus derived helpers `--hover`, `--active` (subtle interaction washes built from `--text`).

### Spectrum variables

`--spec-coral`, `--spec-blue`, `--spec-yellow`, `--spec-jade`, `--spec-violet` — used only by
the spectrum module and the wordmark; never by ordinary controls.

### Typography variables

`--font-ui` (Manrope + system fallbacks), `--font-mono` (IBM Plex Mono + system fallbacks);
`--fs-h1: 25px`, `--fs-h2: 17px`, `--fs-body: 15px`, `--fs-ui: 13.5px`, `--fs-label: 12px`,
`--fs-meta: 11px`, `--fs-tech: 12px`; `--lh-reading: 1.7`.

### Geometry variables

`--sidebar-w: 245px`, `--metrics-w: 250px`, `--read-w: 740px`, `--dialog-w: 560px`;
`--h-btn: 38px`, `--h-btn-compact: 30px`, `--h-input: 40px`;
`--r-dialog: 16px`, `--r-composer: 18px`, `--r-btn: 9px`, `--r-sm: 7px`;
4px spacing scale `--sp-1: 4px` … `--sp-8: 32px` (plus a few larger layout gaps as needed).

### Motion variables

`--t-hover: 100ms`, `--t-press: 90ms`, `--t-menu: 140ms`, `--t-dialog: 170ms`,
`--t-sidebar: 180ms`, `--t-theme: 180ms`; `--ease` (natural, non-bouncy cubic-bezier).

### Fonts on disk

`web/fonts/*.woff2` (Manrope 400/500/600/700, IBM Plex Mono 400/500 — latin subset),
declared in `web/fonts.css`. No runtime font requests of any kind.

### JavaScript module contracts (integration seams)

- `web/spectrum.js` → `window.JerrySpectrum.attach(el)` returns
  `{ setState("idle"|"thinking"|"generating"|"completed"|"error"), destroy() }`. Handles DPR
  cap, visibility pause, and reduced motion internally.
- `web/dashboard.js` → `window.JerryDashboard.mount(container)` and
  `window.JerryDashboard.render(data)` where `data` carries model name, engine status, the
  latest stats snapshot, advanced settings, telemetry history, and last error — all fed by
  `app.js`, which owns every `invoke` call.
- `app.js` remains the only file that talks to the backend; new modules never call `invoke`.
