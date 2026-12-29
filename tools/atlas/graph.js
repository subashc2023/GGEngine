const { commits, paths, graphs } = data;
const last = commits.length - 1;
const esc = (s) =>
  String(s).replace(
    /[&<>"']/g,
    (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c],
  );
const fmt = (n) => n.toLocaleString('en-US');
const compact = (n) => (n < 1000 ? fmt(n) : (n / 1000).toFixed(1) + 'k');
const dateText = (i, year = true) =>
  new Date(commits[i].date + 'T12:00Z').toLocaleDateString('en-US', {
    month: 'short',
    day: 'numeric',
    year: year ? 'numeric' : undefined,
    timeZone: 'UTC',
  });
const sha = (i) => commits[i].sha.slice(0, 7);
const findRev = (s) => commits.findIndex((c) => c.sha.startsWith(s));
const palette = {
  'Apps & games': '#54e1be',
  Runtime: '#aa91ff',
  Graphics: '#5bb9ff',
  Tools: '#ffb369',
  Services: '#f18bbe',
  Foundation: '#96aaca',
};
const [clients, runtime, graphics, tools, services, base] = Object.keys(palette);
// Fixed coordinates keep a package in place as its neighbors appear and disappear.
const nodes = {
  apps: [114, 62, clients, 'Apps', ['editor', 'player', 'sandbox']],
  games: [
    326,
    54,
    clients,
    'Games',
    ['showcase', 'shards', 'cards', 'fps', 'platformer', 'rts', 'topdown', 'tps', 'delve', 'foxball'],
  ],
  cook: [565, 59, tools],
  tools: [827, 64, tools, 'Tooling', ['gg', 'gg-art', 'gg-lab']],
  net: [91, 217, services, 'Networking', ['gg-relay', 'relay']],
  'gg-engine': [402, 203, runtime],
  content: [667, 208, services, 'UI & assets', ['gg-ui', 'gg-model', 'gg-type', 'gg-msdf', 'gg-bidi']],
  api: [903, 223, tools, 'Protocol', ['gg-api', 'gg-sha256']],
  'gg-sim': [231, 337, runtime],
  'gg-world': [509, 343, runtime],
  'gg-macros': [762, 351, base],
  'gg-bvh': [81, 465, graphics],
  'gg-renderer': [299, 475, graphics],
  'gg-gpu': [512, 473, graphics],
  'gg-core': [716, 473, base],
  'gg-diag': [918, 473, base],
};
const phone = {
  apps: [70, 48],
  games: [223, 48],
  cook: [380, 48],
  net: [70, 175],
  'gg-engine': [223, 175],
  tools: [380, 175],
  'gg-sim': [70, 317],
  content: [221, 317],
  api: [383, 317],
  'gg-world': [74, 450],
  'gg-macros': [380, 450],
  'gg-bvh': [70, 578],
  'gg-renderer': [223, 578],
  'gg-gpu': [380, 578],
  'gg-core': [305, 702],
  'gg-diag': [123, 702],
};
let narrow = false;
const point = (k) => (narrow ? phone[k] : nodes[k]);
const groupOf = {};
for (const [key, n] of Object.entries(nodes)) {
  n[3] ??= key;
  n[4] ??= [key];
  for (const name of n[4]) groupOf[name] = key;
}
for (const graph of graphs) {
  for (const [name, p] of Object.entries(graph)) {
    if (!groupOf[name]) {
      const group = p.path.startsWith('games/')
        ? 'games'
        : p.path.startsWith('apps/')
          ? 'apps'
          : p.path.startsWith('tools/')
            ? 'tools'
            : 'content';
      groupOf[name] = group;
      if (!nodes[group][4].includes(name)) nodes[group][4].push(name);
    }
  }
}
const col = (key) => palette[nodes[key][2]];
const pkgColor = (name) => col(groupOf[name]);
const ownerByPath = new Map(graphs.flatMap((g) => Object.entries(g).map(([k, v]) => [v.path, k])));
const owners = paths.map((path) => {
  const p = path.split('/');
  return ownerByPath.get(p.slice(0, 3).join('/')) || ownerByPath.get(p.slice(0, 2).join('/'));
});
const isSource = paths.map((p) => /\.(rs|slang|luau)$/.test(p) && !p.includes('/vendor/'));
const blank = () => ({ lines: 0, files: 0, source: 0 });
const files = new Map(),
  stats = {},
  total = blank();
for (const c of commits) {
  for (const [id, value] of c.changes) {
    const key = owners[id],
      before = files.get(id);
    for (const s of [total, (stats[key] ??= blank())]) {
      s.lines += (value ?? 0) - (before ?? 0);
      const delta = Number(value !== null) - Number(before !== undefined);
      s.files += delta;
      if (isSource[id]) s.source += delta;
    }
    if (value === null) files.delete(id);
    else files.set(id, value);
  }
  c.packages = graphs[c.graph];
  c.stats = Object.fromEntries(Object.keys(c.packages).map((k) => [k, { ...stats[k] }]));
  c.total = { ...total };
  c.totals = Object.keys(palette).map((cat) =>
    Object.keys(c.stats).reduce(
      (sum, k) => sum + (nodes[groupOf[k]][2] === cat ? c.stats[k].lines : 0),
      0,
    ),
  );
}
let fileRevision = last;
function inventory(i) {
  if (i < fileRevision) {
    files.clear();
    fileRevision = -1;
  }
  while (fileRevision < i) {
    for (const [id, n] of commits[++fileRevision].changes) {
      if (n === null) files.delete(id);
      else files.set(id, n);
    }
  }
  return files;
}

let rev = last,
  view = 'map',
  selected = 'gg-engine',
  relation = 'deps',
  links = 'key',
  timer;
const current = () => commits[rev];
const graph = () => current().packages;
const members = (k) => nodes[k][4].filter((p) => graph()[p]);
const group = () => groupOf[selected] || selected;
const shortLabel = (k) => esc(nodes[k][3]);
function colors(k) {
  const c = col(k);
  return `--tone:${c};--edge:color-mix(in srgb,${c} 78%,white);--top:color-mix(in srgb,${c} 68%,#16182a);--left:color-mix(in srgb,${c} 44%,#11132b);--right:color-mix(in srgb,${c} 20%,#101322)`;
}
function illustration(k) {
  return `<svg class="object" viewBox="-38 -36 76 72" stroke="var(--edge)" stroke-linejoin="round" stroke-linecap="round" aria-hidden="true" style="${colors(k)}">${art[k]}</svg>`;
}
const keyEdges = new Set([
  'apps gg-engine',
  'games gg-engine',
  'cook gg-engine',
  'tools api',
  'cook api',
  'tools content',
  'gg-engine gg-renderer',
  'gg-engine net',
  'gg-engine content',
  'gg-engine gg-world',
  'gg-engine gg-sim',
  'gg-engine gg-macros',
  'gg-engine api',
  'gg-sim gg-world',
  'gg-world gg-macros',
  'gg-world gg-renderer',
  'gg-sim gg-renderer',
  'gg-renderer gg-gpu',
  'gg-renderer gg-bvh',
  'gg-gpu gg-core',
  'gg-core gg-diag',
]);
function mapEdges(mode = links) {
  const edges = new Map();
  for (const [p, entry] of Object.entries(graph())) {
    for (const [q, kinds] of Object.entries(entry.deps)) {
      const a = groupOf[p],
        b = groupOf[q],
        key = a + ' ' + b;
      if (a === b) continue;

      if (mode === 'key' && !kinds.includes('normal') && !kinds.includes('optional')) continue;
      const firstFontLibrary = p === 'gg-msdf' && q === 'gg-core' && !graph()['gg-engine'].deps[p];
      if (mode === 'key' && !keyEdges.has(key) && !firstFontLibrary) continue;
      if (!edges.has(key)) edges.set(key, { a, b, pairs: [], normal: false });
      const edge = edges.get(key);
      edge.pairs.push(p + ' → ' + q + ' (' + kinds.join(', ') + ')');
      edge.normal ||= kinds.includes('normal');
    }
  }
  return [...edges.values()];
}
// Separate the ports on the runtime hub and route around labels on the main paths.
const routes = {
  'gg-engine api': [455, 177, 'C566 105 782 132', 871, 200, 37],
  'gg-engine gg-macros': [454, 236, 'C559 264 644 351', 722, 351, 0],
  'apps gg-engine': [150, 62, 'C250 62 239 179', 345, 179, 0],
  'games gg-engine': [326, 112, 'C326 134 376 121', 376, 149, 90],
  'cook gg-engine': [536, 83, 'C506 119 447 103', 431, 150, 108],
  'gg-engine net': [345, 213, 'C264 213 209 217', 131, 217, 180],
  'gg-engine content': [459, 203, 'C516 203 566 208', 630, 208, 0],
  'gg-engine gg-sim': [359, 241, 'C321 277 231 239', 231, 298, 90],
  'gg-engine gg-world': [446, 241, 'C479 276 509 254', 509, 304, 90],
  'gg-engine gg-renderer': [402, 278, 'C402 343 358 374', 316, 437, 124],
  'gg-sim gg-renderer': [231, 392, 'C231 418 269 406', 279, 439, 73],
  'gg-world gg-renderer': [480, 365, 'C448 378 460 450', 334, 450, 180],
  'cook api': [602, 59, 'C757 59 696 223', 862, 223, 0],
  'tools api': [855, 84, 'C887 113 903 125', 903, 186, 90],
  'tools content': [795, 88, 'C760 120 667 111', 667, 168, 90],
};
const mobileRoutes = {
  'gg-engine api': [268, 203, 'C305 228 372 237', 372, 277, 90],
  'cook api': [410, 48, 'C449 48 455 317', 419, 317, 180],
  'gg-engine gg-sim': [181, 213, 'C148 246 70 220', 70, 279, 90],
  'gg-engine gg-world': [192, 225, 'C142 283 183 450', 110, 450, 180],
  'gg-engine gg-renderer': [267, 217, 'C320 265 320 411 267 464 S223 500', 223, 539, 90],
  'gg-sim gg-renderer': [103, 338, 'C156 383 166 464', 211, 539, 60],
  'gg-world gg-renderer': [74, 505, 'C74 525 146 543', 186, 565, 28],
  'tools content': [349, 193, 'C316 207 287 267', 245, 286, 155],
  'gg-gpu gg-core': [380, 632, 'C380 656 338 641', 318, 666, 127],
};
function drawEdge({ a, b, pairs, normal }, idx, still = false) {
  const xy = still ? (k) => nodes[k] : point;
  const [x, y] = xy(a),
    [u, v] = xy(b),
    dx = u - x,
    dy = v - y;
  const sx = Math.sign(dx),
    sy = Math.sign(dy);
  const main = still ? a === 'gg-engine' || b === 'gg-engine' : a === group() || b === group();
  const wide = Math.abs(dx) > Math.abs(dy) * 1.45;
  const start = a === 'gg-engine' ? 56 : 34,
    end = b === 'gg-engine' ? 59 : 38;
  let x1 = x + sx * (wide ? start : Math.min(Math.abs(dx) * 0.32, start * 0.65));
  let y1 = y + (wide ? 0 : sy * (sy > 0 ? start + 20 : start));
  let x2 = u - sx * (wide ? end : Math.min(Math.abs(dx) * 0.32, end * 0.6));
  let y2 = v - (wide ? 0 : sy * (sy < 0 ? end + 22 : end));
  const mx = (x1 + x2) / 2,
    my = (y1 + y2) / 2;
  const control = wide ? `${mx} ${y1} ${mx} ${y2}` : `${x1} ${my} ${x2} ${my}`;
  let angle = wide ? (sx > 0 ? 0 : 180) : sy * 90;
  let d = `M${x1} ${y1}C${control} ${x2} ${y2}`;
  const port = (narrow && !still ? mobileRoutes : routes)[a + ' ' + b];
  if (port) {
    const [xs, ys, curve, xe, ye, deg] = port;
    x1 = xs;
    y1 = ys;
    x2 = xe;
    y2 = ye;
    angle = deg;
    d = `M${x1} ${y1}${curve} ${x2} ${y2}`;
  }
  const opacity = links === 'all' ? (main ? 0.86 : 0.26) : main ? 0.98 : 0.72;
  const signal =
    !still && main && links !== 'all' && !matchMedia('(prefers-reduced-motion: reduce)').matches;
  return `<g class="wire" data-from="${a}" data-to="${b}" style="--alpha:${opacity}">
    <linearGradient id="line${idx}" gradientUnits="userSpaceOnUse" x1="${x1}" x2="${x2}" y1="${y1}" y2="${y2}"><stop stop-color="${col(a)}"/><stop offset="1" stop-color="${col(b)}"/></linearGradient>
    <path d="${d}" stroke="url(#line${idx})" stroke-width="${main ? 1.9 : 1.5}" ${normal ? '' : 'stroke-dasharray="4 5"'} fill="none"/>
    <circle cx="${x1}" cy="${y1}" r="2.4" fill="${col(a)}"/>
    <path d="M-7 -4L1 0L-7 4Z" fill="${col(b)}" transform="translate(${x2} ${y2}) rotate(${angle})"/>
    ${signal ? `<circle r="2.4" fill="#efeaff"><animateMotion path="${d}" dur="${3.2 + (idx % 3)}s" begin="-${idx * 0.7}s" repeatCount="indefinite"/></circle>` : ''}
    <path d="${d}" stroke="transparent" stroke-width="12" fill="none" data-hint="${esc(pairs.join('\n'))}"/>
  </g>`;
}

// The SVG stays usable in viewers that lack CSS variables, color-mix and SMIL.
function overview() {
  const lines = mapEdges('key')
    .map((edge, i) => drawEdge(edge, i, true))
    .join('');
  const symbols = Object.keys(nodes)
    .filter((k) => members(k).length)
    .map((k) => {
      const [x, y] = nodes[k],
        c = col(k),
        hero = k === 'gg-engine';
      const mix = (t) =>
        '#' +
        c
          .slice(1)
          .match(/../g)
          .map((v) =>
            Math.round(21 * (1 - t) + parseInt(v, 16) * t)
              .toString(16)
              .padStart(2, '0'),
          )
          .join('');
      const label =
        members(k).length === 1 ? esc(members(k)[0]) : shortLabel(k) + ' · ' + members(k).length;
      const glyph = art[k]
        .replaceAll('var(--top)', mix(0.68))
        .replaceAll('var(--left)', mix(0.46))
        .replaceAll('var(--right)', mix(0.22))
        .replaceAll('var(--edge)', c);
      return `<g transform="translate(${x} ${y})"><title>${esc(members(k).join(', '))}</title>
      ${hero ? '<circle r="50" fill="#201b38" stroke="#896aea"/><circle r="55" fill="none" stroke="#65529e" stroke-dasharray="3 5"/>' : ''}
      <g transform="scale(${hero ? 1.33 : 1})" stroke-linecap="round" stroke-linejoin="round" stroke="${c}">${glyph}</g>
      <text y="${hero ? 67 : 48}" font-family="Menlo,Consolas,monospace" text-anchor="middle" stroke="#0d101a" stroke-width="7" paint-order="stroke" stroke-linejoin="round" font-weight="bold" font-size="${hero ? 19 : 15}" fill="${hero ? c : '#f0f1ff'}">${label}</text>
    </g>`;
    })
    .join('');
  const key = Object.entries(palette)
    .map(
      ([name, c], i) =>
        `<circle cx="${42 + i * 169}" cy="655" r="4.5" fill="${c}"/><text x="${54 + i * 169}" y="660">${esc(name)}</text>`,
    )
    .join('');
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1040 688" width="1040" height="688" font-family="Helvetica,Arial,sans-serif" font-size="15" fill="#bcc5da">
  <title>GGEngine · Key package dependencies at ${sha(rev)}</title>
  <defs><pattern id="dots" width="18" height="18" patternUnits="userSpaceOnUse"><circle cx="2" cy="2" r=".9" fill="#252939"/></pattern></defs>
  <rect width="1040" height="688" fill="#0d101a"/><rect y="82" width="1040" height="538" fill="url(#dots)"/>
  <text x="36" y="36" fill="#e5dfff" font-size="24" font-weight="bold">GGEngine Atlas</text>
  <text x="36" y="61">Key links point to dependencies. Numbers show packages in each group.</text>
  <text x="1005" y="35" text-anchor="end" fill="#c5b2ff">${dateText(rev)} · ${sha(rev)}</text>
  <text x="1005" y="61" text-anchor="end">${Object.keys(graph()).length} packages · ${fmt(current().total.lines)} source lines</text>
  <path stroke="#2e3244" d="M0 82H1040M0 620H1040"/>
  <g transform="translate(20 84)">${lines}${symbols}</g>${key}</svg>`;
}
