// Draws docs/speed-light.svg and docs/speed-dark.svg for the README: node docs/speed.mjs
import fs from "node:fs";

/** The median seconds of three runs, or how long a run went on that was stopped. */
const STOPPED = { mootant: { pathe: 290 } };
const SECONDS = {
  defu: { "@dqn/maomao": 0.94, "@stryker-mutator/core": 2.73, "@mizchi/mutator": 2.81, mootant: 3.58 },
  scule: { "@dqn/maomao": 2.15, "@stryker-mutator/core": 2.79, "@mizchi/mutator": 5.26, mootant: 7.93 },
  "cookie-es": { "@dqn/maomao": 3.59, "@stryker-mutator/core": 9.37, "@mizchi/mutator": 11.35, mootant: 16.94 },
  ufo: { "@dqn/maomao": 11.01, "@stryker-mutator/core": 15.38, "@mizchi/mutator": 26.83, mootant: 29.45 },
  pathe: { "@dqn/maomao": 56.52, "@stryker-mutator/core": 62.88, "@mizchi/mutator": 63.7 },
};
const TOOLS = ["@dqn/maomao", "@stryker-mutator/core", "@mizchi/mutator", "mootant"];
const THEMES = {
  light: { surface: "#ffffff", text: "#191919", muted: "#666666", axis: "#c2c2c2", own: "#257de0", other: "#b4b4b4" },
  dark: { surface: "#191919", text: "#efefef", muted: "#9c9c9c", axis: "#474747", own: "#338ced", other: "#6a6a6a" },
};
const WIDTH = 720;
const BAR = { height: 14, step: 20, from: 262, most: 376 };
const TOP = 76;
const GROUP = TOOLS.length * BAR.step + 22;
const height = TOP + Object.keys(SECONDS).length * GROUP;

/** Square at the baseline, and rounded at the end that tells the value. */
const barOf = (y, width) => {
  const r = Math.min(4, width);
  return `M${BAR.from} ${y}h${width - r}q${r} 0 ${r} ${r}v${BAR.height - 2 * r}q0 ${r} ${-r} ${r}h${r - width}z`;
};

const draw = ({ surface, text, muted, axis, own, other }) => {
  const groups = Object.entries(SECONDS).map(([library, seconds], at) => {
    const top = TOP + at * GROUP;
    const of = (tool) => STOPPED[tool]?.[library] ?? seconds[tool];
    const longest = Math.max(...TOOLS.map(of));
    const rows = TOOLS.map((tool, row) => {
      const [y, isOwn] = [top + row * BAR.step, tool === "@dqn/maomao"];
      const width = Number(((of(tool) / longest) * BAR.most).toFixed(1));
      const label = STOPPED[tool]?.[library] ? `&gt; ${of(tool)} s` : `${(Math.round(of(tool) * 10) / 10).toFixed(1)} s`;
      const [fill, weight] = isOwn ? [text, 600] : [muted, 400];
      return `<text x="${BAR.from - 10}" y="${y + 11}" text-anchor="end" fill="${fill}" font-weight="${weight}">${tool}</text>
<path d="${barOf(y, width)}" fill="${isOwn ? own : other}"/>
<text x="${BAR.from + width + 8}" y="${y + 11}" fill="${fill}" font-weight="${weight}">${label}</text>`;
    });
    const end = top + (TOOLS.length - 1) * BAR.step + BAR.height;
    return `<text x="24" y="${top + 11}" fill="${text}" font-size="14" font-weight="600">${library}</text>
${rows.join("\n")}
<path d="M${BAR.from - 0.5} ${top - 3}V${end + 3}" stroke="${axis}"/>`;
  });
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${WIDTH} ${height}" width="${WIDTH}" height="${height}" role="img" aria-label="Seconds that each tool takes for five libraries, as in the table of the README" font-family="system-ui, -apple-system, 'Segoe UI', sans-serif" font-size="12">
<rect width="${WIDTH}" height="${height}" rx="8" fill="${surface}"/>
<text x="24" y="32" fill="${text}" font-size="16" font-weight="600">Seconds to test a whole library</text>
<text x="24" y="52" fill="${muted}">Shorter is better. Each library has a scale of its own.</text>
${groups.join("\n")}
</svg>
`;
};

for (const [name, theme] of Object.entries(THEMES)) fs.writeFileSync(new URL(`speed-${name}.svg`, import.meta.url), draw(theme));
