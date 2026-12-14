import { refugioRules } from "./app-ui.generated";

// Only the chosen rules go in the app. No theme registry is needed at runtime.
export const designs = {
  neutral: {
    name: "Neutral", description: "Quiet surfaces, comfortable spacing and a monochrome accent that follows the system.",
    accent: "#0a0a0a", css: "",
  },
  refugio: {
    name: "Refugio", description: "Warm paper by day, midnight blue after dark. Rounded cards and expressive headings.",
    accent: "#c64014", css: refugioRules,
  },
  linear: {
    name: "Linear", description: "Compact controls, fine dividers and a cool palette for data-heavy tools.",
    accent: "#5e56cf",
    css: `:root {
  --ds-canvas: #f7f8fb; --ds-subtle: #eff1f6; --ds-border: #dee1ea;
  --ds-text: #20232e; --ds-muted: #595f73; --ds-radius-lg: 8px; --ds-radius: 5px;
  --ds-shadow: 0 1px 3px #151b3010;
}
@media (prefers-color-scheme: dark) {
  :root { --ds-canvas: #101115; --ds-surface: #17181d; --ds-field: #14151a; --ds-subtle: #20222a;
    --ds-border: #30323d; --ds-text: #eeeef2; --ds-muted: #aaaebe; }
}
:root .ui-page-header { gap: 12px; margin-bottom: 18px; }
:root .ui-title { font-size: clamp(22px, 4vw, 30px); letter-spacing: -.035em; font-weight: 620; }
:root .ui-list-item { padding: 10px 2px; gap: 10px; }
:root .ui-list-main > p, :root .ui-table { font-size: 13px; }
:root .ui-button, :root .ui-input, :root .ui-select { min-height: 32px; padding: 5px 10px; font-size: 13px; }
:root .ui-table :is(td, th) { padding: 8px 12px; }`,
  },
  pasaje: {
    name: "Pasaje", description: "Warm paper, bold titles, square controls and offset shadows in the original poster style.",
    accent: "#ff5326",
    css: `:root {
  --ds-font: "Helvetica Neue", Helvetica, Arial, sans-serif; --ds-mono: ui-monospace, Menlo, monospace;
  --ds-canvas: #f8f6ee; --ds-surface: #fffefa; --ds-text: #171a19; --ds-muted: #454645;
  --ds-border: #cccac0; --ds-subtle: #efeee7; --ds-line: var(--ds-text); --ds-stroke: var(--ds-text);
  --ds-radius: 0; --ds-radius-sm: 0; --ds-radius-lg: 0; --ds-shadow: 4px 4px 0 #171a19;
}
@media (prefers-color-scheme: dark) {
  :root { --ds-canvas: #151716; --ds-surface: #222422; --ds-field: #151716; --ds-text: #f8f6ee;
    --ds-muted: #c6c6bf; --ds-border: #595b54; --ds-subtle: #30322e; --ds-shadow: 4px 4px 0 #070707; }
}
:root .ui-page-header { border-bottom: 1px solid var(--ds-line); padding-bottom: 24px; }
:root .ui-title { font-size: clamp(34px, 7vw, 56px); letter-spacing: -.055em; font-weight: 750; }
:root .ui-eyebrow, :root .ui-badge { font: 500 12px/1.5 var(--ds-mono); text-transform: uppercase; letter-spacing: .07em; border-radius: 0; }
:root .ui-button { min-height: 40px; font-weight: 700; border-radius: 0; }
:root .ui-button-primary { border-color: var(--ds-line); box-shadow: 2px 2px 0 var(--ds-line); }`,
  },
} as const;

export type DesignId = keyof typeof designs;
export type DesignChoice = { designSystem?: DesignId; accent?: string };

export const designGuide = {
  default: "neutral",
  choices: Object.entries(designs).map(([designSystem, { name, description, accent }]) => ({ designSystem, name, description, accent })),
  create: { tool: "project_create", arguments: { name: "Bookings", template: "form", designSystem: "linear", accent: "#146c60" } },
  cli: "konae init --dir bookings --template form --design-system linear --accent '#146c60'",
  usage: "Offer Refugio for warm, rounded pages or Neutral for a compact monochrome interface. Ask which one the owner prefers when creating an app. Linear and Pasaje remain available by name. An optional #RRGGBB accent sets the primary fill and derives contrasting text. Read app/styles.css first and preserve the selected design and accent when adapting another template. Add app rules at the end. Use --ds-canvas, --ds-surface, --ds-text, --ds-muted, --ds-border and --ds-radius. Pair --ds-accent with --ds-on-accent. Keep focus visible and check both color schemes.",
  example: '<main class="ui-page"><header class="ui-page-header"><h1 class="ui-title">Bookings</h1></header><form class="ui-form"><label class="ui-field">Name<input class="ui-input" required></label><button class="ui-button ui-button-primary">Book</button></form></main>',
  collections: "Use ul.ui-list > li.ui-list-item with .ui-list-main and .ui-list-end, or table.ui-table for tabular data. Use .ui-alert for feedback.",
};

export const accentRules = `:root {
  --ds-accent: ACCENT;
  --ds-on-accent: FOREGROUND;
  --ds-accent-hover: color-mix(in srgb, var(--ds-accent), SHADE 10%);
  --ds-accent-soft: color-mix(in srgb, var(--ds-accent) 14%, var(--ds-surface));
}
:root .ui-badge-accent { background: var(--ds-accent); color: var(--ds-on-accent); border-color: var(--ds-accent); }`;

export function accentForeground(hex: string) {
  if (!/^#[0-9a-f]{6}$/i.test(hex)) throw Error("Accent must be a color in #RRGGBB format.");
  const [r, g, b] = [1, 3, 5].map((i) => {
    const n = parseInt(hex.slice(i, i + 2), 16) / 255;
    return n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.179128784747792 ? "#000" : "#fff";
}

export function styleTemplate(css: string, { designSystem = "neutral", accent }: { designSystem?: string; accent?: string } = {}) {
  if (!Object.hasOwn(designs, designSystem)) throw Error("Choose a design system: neutral, refugio, linear or pasaje.");
  const design = designs[designSystem as DesignId];
  const color = accent ?? (designSystem === "neutral" ? undefined : design.accent);
  if (color === undefined) return css;
  const text = accentForeground(color);
  const rules = designSystem === "refugio" && accent === undefined ? "" : accentRules.replace("ACCENT", color).replace("FOREGROUND", text).replace("SHADE", text === "#000" ? "#fff" : "#000");
  return `/* Konae design: ${designSystem} ${color} */\n${css.replace(/^\/\* Konae design: neutral \*\/\n/, "")}\n${design.css}\n${rules && rules + "\n"}`;
}
