const $ = (s) => document.querySelector(s);
const $$ = (s) => Array.from(document.querySelectorAll(s));

const guide = JSON.parse($('#guide').textContent);
const tourRev = findRev(guide.revision);
const marks = guide.milestones
  .map(([id, title, body]) => ({ i: findRev(id), title, body }))
  .filter((m) => m.i >= 0);
const views = { map: 'Architecture', files: 'Files', history: 'History', tour: 'Walkthroughs' };
let zoom = 1,
  panX = 0,
  panY = 0,
  folder = '',
  metric = 'lines',
  fileId = null,
  tour = 0,
  step = 0;
const stage = $('#stage'),
  panel = $('#detail'),
  body = $('#view'),
  track = $('#chart'),
  slider = $('#chart input');
const dot = (color) => `<span class="dot" style="--dot:${color}"></span>`;
const button = (act, label, attrs = '', cls = 'plain') =>
  `<button class="${cls}" data-action="${act}" ${attrs}>${label}</button>`;
const control = (act, img, label) => button(act, icon(img), `title="${label}" aria-label="${label}"`);
function picklist(id, items, value, img) {
  return `<label class="select">${icon(img, 16)}<select aria-label="${id}" id="${id}">${Object.entries(
    items,
  )
    .map(([k, v]) => `<option value="${k}" ${k == value ? 'selected' : ''}>${esc(v)}</option>`)
    .join('')}</select>${icon('down', 13)}</label>`;
}
const badge = (txt) => `<span class="badge">${esc(txt)}</span>`;
const copy = (value) =>
  button(
    'copy',
    icon('copy', 15),
    `data-text="${esc(value)}" aria-label="Copy ${esc(value)}" title="Copy"`,
  );
const pathRow = (path) => `<div class="row path"><code>${esc(path)}</code>${copy(path)}</div>`;
const linkTo = (name, label, cls = 'item') => button('pkg', label, `data-name="${esc(name)}"`, cls);
const pkgRow = (p, meta = '') =>
  linkTo(p, `${dot(pkgColor(p))}<code>${esc(p)}</code><small>${esc(meta)}</small>${icon('right', 14)}`);
const openFiles = (p, label = 'Browse files') =>
  button('folder', icon('folder', 16) + label + icon('right', 14), `data-path="${esc(p)}"`, 'browse');
const legend = () =>
  Object.entries(palette)
    .map(([k, v]) => `<span>${dot(v)}${k}</span>`)
    .join('');
function drawNode(k) {
  const [x, y] = point(k),
    isMain = k === 'gg-engine',
    active = group() === k;
  const list = members(k);
  const label = list.length === 1 ? esc(list[0]) : shortLabel(k);
  const count = list.length > 1 ? `<small>${list.length}</small>` : '';
  const value = list.reduce((s, p) => s + current().stats[p].lines, 0);
  return `<button data-action="node" class="node ${isMain ? 'primary' : ''}" data-key="${k}" aria-pressed="${active}" style="left:${x}px;top:${y}px;${colors(k)}" data-hint="${esc(list.join(' · '))}&#10;${fmt(value)} source lines&#10;Double-click or zoom in to explore">
    <span class="halo"></span>${illustration(k)}
    <span class="caption">${label}${count}</span>
  </button>`;
}
function focusedMap() {
  const k = group();
  const names = graph()[selected] ? [selected] : members(k);
  const left = [],
    right = [];
  for (const [p, entry] of Object.entries(graph())) {
    for (const [q, kinds] of Object.entries(entry.deps)) {
      if (names.includes(q) && !names.includes(p)) left.push([p, kinds, q]);
      if (names.includes(p) && !names.includes(q)) right.push([q, kinds, p]);
    }
  }
  const height = Math.max(400, Math.max(left.length, right.length) * 38 + 58);
  const width = narrow ? 500 : 940,
    cx = width / 2,
    cy = height / 2;
  const wires = [],
    buttons = [];
  for (const [list, sign] of [
    [left, -1],
    [right, 1],
  ]) {
    const x = cx + sign * (narrow ? 166 : 312);
    const gutter = narrow ? 74 : 98;
    const spacing = Math.min(65, (height - 56) / Math.max(list.length, 1));
    const top = cy - ((list.length - 1) * spacing) / 2;
    const heading = sign === -1 ? 'Used by' : 'Depends on';
    buttons.push(
      `<strong class="col-title" style="left:${x}px;top:${top - 36}px">${heading} · ${list.length}</strong>`,
    );
    list
      .sort(([a], [b]) => a.localeCompare(b))
      .forEach(([p, kinds, peer], i) => {
        const y = top + i * spacing;
        const x1 = cx + sign * (narrow ? 34 : 63),
          x2 = x - sign * gutter;
        const mx = (x1 + x2) / 2;
        const hint = (sign === -1 ? p + ' → ' + peer : peer + ' → ' + p) + ' (' + kinds.join(', ') + ')';
        wires.push(
          `<path d="M${x1} ${cy}C${mx} ${cy} ${mx} ${y} ${x2} ${y}" stroke="${pkgColor(p)}" fill="none" stroke-width="1.6" opacity=".76" ${kinds.includes('normal') ? '' : 'stroke-dasharray="4 4"'}/>`,
        );
        const extra = names.length > 1 ? peer : kinds.includes('normal') ? '' : kinds.join(' · ');
        buttons.push(
          button(
            'pkg',
            dot(pkgColor(p)) + `<code>${esc(p)}</code><small>${esc(extra)}</small>`,
            `data-name="${esc(p)}" data-hint="${esc(hint)}" style="left:${x}px;top:${y}px;width:${2 * gutter}px;--tone:${pkgColor(p)}"`,
            'neighbor',
          ),
        );
      });
  }
  const center = `<div class="hub" style="left:${cx}px;top:${cy}px">${illustration(k)}<code>${esc(graph()[selected] ? selected : nodes[k][3])}</code></div>`;
  return surface(width, height, wires.join(''), center + buttons.join(''));
}
function surface(width, height, wires, labels) {
  return `<div id="space" style="width:${width}px;height:${height}px;margin:${-height / 2}px 0 0 ${-width / 2}px"><svg viewBox="0 0 ${width} ${height}" id="wires">${wires}</svg>${labels}</div>`;
}
function map() {
  narrow = matchMedia('(max-width:620px)').matches;
  if (scope) return scopeView();
  const nlinks = Object.values(graph()).reduce((s, x) => s + Object.keys(x.deps).length, 0);
  $('#bar').innerHTML =
    `<div class="row mapcount" aria-label="${Object.keys(graph()).length} packages · ${nlinks} links">${icon('cube', 16)}${Object.keys(graph()).length} packages <span>·</span> ${nlinks} dependencies</div>` +
    `<div class="row">${picklist('links', { key: 'Key links', all: 'All links', focus: 'Direct neighbors' }, links, 'filter')}${control('svg', 'export', 'Save key links as SVG')}</div>`;
  body.innerHTML =
    links === 'focus'
      ? focusedMap()
      : surface(
          narrow ? 450 : 1000,
          narrow ? 766 : 536,
          mapEdges()
            .map((edge, i) => drawEdge(edge, i))
            .join(''),
          Object.keys(nodes)
            .filter((k) => members(k).length)
            .map(drawNode)
            .join(''),
        );
  $('#below').innerHTML =
    `<div class="zoom">${control('out', 'minus', 'Zoom out')}${button('fit', Math.round(zoom * 100) + '%', 'title="Reset zoom"')}${control('in', 'plus', 'Zoom in')}${control('fit', 'fit', 'Fit map')}</div><div class="legend">${legend()}</div>`;
  transform();
  inspect();
}
function transform() {
  const space = $('#space');
  const detail = $('#cells') || $('#call-map');
  if (!space && !detail) return;
  body.style.touchAction = zoom > 1 ? 'none' : 'pan-y';
  $('.zoom button:nth-child(2)').textContent = Math.round(zoom * 100) + '%';
  if (detail) {
    detail.style.transform = `translate(${panX}px,${panY}px) scale(${zoom})`;
    return;
  }
  const scale = Math.min(body.clientWidth / space.offsetWidth, body.clientHeight / space.offsetHeight);
  const stretch =
    narrow || links === 'focus' ? 1 : Math.min(1.23, body.clientWidth / (space.offsetWidth * scale));
  space.style.setProperty('--unscale', 1 / stretch);
  space.style.transform = `translate(${panX}px,${panY}px) scale(${scale * zoom * stretch},${scale * zoom})`;
}
function tabs(names, active, act) {
  return `<div class="tabs">${Object.entries(names)
    .map(([key, name]) => button(act, name, `data-key="${key}" aria-pressed="${key === active}"`))
    .join('')}</div>`;
}
function head(label, content, action = '') {
  panel.innerHTML = `<div class="panelhead">${label}${action}${control('collapse', 'close', 'Hide details')}</div><div class="inner">${content}</div>`;
}
function spark(key) {
  const vals = commits.map((c) =>
    nodes[key][4].reduce(
      (s, k) => s + (selected === key || selected === k ? c.stats[k]?.lines || 0 : 0),
      0,
    ),
  );
  const peak = Math.max(...vals, 1);
  const xy = (v, i) => `${(320 * i) / Math.max(1, last)},${48 - (44 * v) / peak}`;
  const points = vals.map(xy).join(' ');
  return `<svg class="spark" viewBox="0 0 320 52" preserveAspectRatio="none" aria-label="Source lines over all commits" role="img">
    <linearGradient id="fade" x2="0" y2="1"><stop stop-color="currentColor" stop-opacity=".35"/><stop offset="1" stop-color="currentColor" stop-opacity=".03"/></linearGradient>
    <polygon points="0,52 ${points} 320,52" fill="url(#fade)"/><polyline points="${points}" stroke="currentColor" fill="none" stroke-width="1.7"/>
    <circle cx="${(320 * rev) / Math.max(1, last)}" cy="${48 - (44 * vals[rev]) / peak}" r="3" fill="currentColor" stroke="#eeeaff" stroke-width="1.5"/></svg>`;
}
function inspect() {
  const k = group(),
    entry = graph()[selected],
    list = members(k);
  const title = entry ? esc(selected) : shortLabel(k);
  const stats = (entry ? [selected] : list).map((n) => current().stats[n]);
  const files = stats.reduce((s, t) => s + t.files, 0),
    lines = stats.reduce((s, t) => s + t.lines, 0);
  let html = `<div class="identity" style="--tone:${col(k)}"><div class="row">${illustration(k)}<div><div class="category">${nodes[k][2]}</div><h2>${title}</h2></div></div>
    ${entry ? pathRow(entry.path) : ''}
    ${entry ? `<p>${rev !== last && commits[last].packages[selected] ? '<small>Current role</small><br>' : ''}${esc(guide.roles[selected] || entry.path)}</p>` : ''}
    <div class="metrics"><div><strong>${fmt(lines)}</strong>Source lines</div><div><strong>${fmt(files)}</strong>Files</div>${spark(k)}</div>
    </div>`;
  html += exploreButton(selected, entry ? 'Explore code' : 'Explore packages');
  if (!entry) {
    html +=
      `<h3>Packages ${badge(list.length)}</h3>` +
      list.map((p) => pkgRow(p, compact(current().stats[p].lines) + ' lines')).join('');
  } else {
    const incoming = Object.fromEntries(
      Object.entries(graph())
        .filter(([, v]) => v.deps[selected])
        .map(([p, v]) => [p, v.deps[selected]]),
    );
    const entries = Object.entries(relation === 'deps' ? entry.deps : incoming).sort(([a], [b]) =>
      a.localeCompare(b),
    );
    html +=
      '<div class="browseRow">' +
      openFiles(entry.path) +
      button(
        'focus',
        icon('map', 16),
        `title="${links === 'focus' ? 'Back to overview' : 'Show direct neighbors'}" aria-label="${links === 'focus' ? 'Back to overview' : 'Show direct neighbors'}"`,
        'browse',
      ) +
      '</div>';
    html += tabs(
      {
        deps: 'Depends on ' + badge(Object.keys(entry.deps).length),
        users: 'Used by ' + badge(Object.keys(incoming).length),
      },
      relation,
      'relation',
    );
    html +=
      entries
        .map(([p, kinds]) =>
          pkgRow(p, kinds.length === 1 && kinds[0] === 'normal' ? '' : kinds.join(' · ')),
        )
        .join('') || '<p>No internal packages in this direction.</p>';
    const first = commits.findIndex((c) => c.packages[selected]);
    html += button(
      'jump',
      icon('clock', 15) + 'First seen ' + dateText(first) + icon('right', 14),
      `data-index="${first}"`,
      'browse',
    );
  }
  const parent =
    entry && list.length > 1 ? button('node', icon('left', 13) + shortLabel(k), `data-key="${k}"`) : '';
  head(parent || (entry ? 'Package' : 'Group'), html);
}

// A binary partition keeps the largest directories legible. The list retains every entry.
function splitTiles(items, x, y, w, h, depth = 0) {
  if (!items.length || w < 3 || h < 3) return '';
  if (items.length === 1) {
    const p = items[0],
      sub = depth < 1 && w > 140 && h > 97 && p.kids.size > 1;
    const children = sub ? splitTiles(sortRows(p), 4, 30, w - 10, h - 36, depth + 1) : '';
    const color = p.color || '#8999bb';
    const label = w > 48 && h > 22 ? `<span>${esc(p.name)}</span>` : '';
    const hint = `${p.path}\n${fmt(p.lines)} lines · ${fmt(p.files)} files`;
    return `<div class="tile ${sub ? 'parent' : ''}" style="left:${x}px;top:${y}px;width:${w}px;height:${h}px;--tile:${color}">
      ${button('entry', label + (label && h > 50 && !sub ? `<small>${compact(p[metric])} ${metric}</small>` : ''), `data-id="${p.id}" data-path="${esc(p.path)}" data-hint="${esc(hint)}" aria-label="${esc(hint)}"`, 'box')}${children}</div>`;
  }
  const sum = items.reduce((s, p) => s + p[metric], 0);
  let mid = 1,
    value = items[0][metric];
  while (mid < items.length - 1 && value + items[mid][metric] / 2 < sum / 2)
    value += items[mid++][metric];
  const a = items.slice(0, mid),
    b = items.slice(mid),
    f = value / sum;
  return w >= h
    ? splitTiles(a, x, y, w * f, h, depth) + splitTiles(b, x + w * f, y, w * (1 - f), h, depth)
    : splitTiles(a, x, y, w, h * f, depth) + splitTiles(b, x, y + h * f, w, h * (1 - f), depth);
}
const sortRows = (node) =>
  [...node.kids.values()]
    .filter((k) => k[metric])
    .sort((a, b) => b[metric] - a[metric] || a.name.localeCompare(b.name));
const fileColor = (path) =>
  palette[{ crates: runtime, games: clients, apps: clients, tools }[path.split('/')[0]] || base];
function tree() {
  const root = { name: 'GGEngine', path: '', kids: new Map(), ...blank() };
  const byPath = new Map([['', root]]);
  for (const [id, n] of inventory(rev)) {
    let node = root;
    const path = paths[id],
      parts = path.split('/');
    const pack = owners[id];
    for (let i = 0; i <= parts.length; i++) {
      node.files++;
      node.lines += n;
      if (isSource[id]) node.source++;
      if (i === parts.length) break;
      const name = parts[i];
      if (!node.kids.has(name)) {
        const key = node.path ? node.path + '/' + name : name;
        const color = pack && key.includes('/') ? pkgColor(pack) : fileColor(key);
        const child = {
          name,
          path: key,
          id: i === parts.length - 1 ? id : -1,
          kids: new Map(),
          color,
          ...blank(),
        };
        node.kids.set(name, child);
        byPath.set(key, child);
      }
      node = node.kids.get(name);
    }
  }
  return byPath;
}
function fileView() {
  const pathsHere = tree();
  if (!pathsHere.has(folder)) folder = '';
  if (!files.has(fileId)) fileId = null;
  const dir = pathsHere.get(folder);
  if (!dir.lines) metric = 'files';
  const crumbs = ['GGEngine', ...folder.split('/').filter(Boolean)];
  $('#bar').innerHTML =
    '<div class="crumbs">' +
    crumbs
      .map((name, i) =>
        button('folder', esc(name), `data-path="${esc(crumbs.slice(1, i + 1).join('/'))}"`),
      )
      .join(icon('right', 12)) +
    '</div>' +
    picklist('metric', { lines: 'Source lines', files: 'File count' }, metric, 'files');
  const pick = fileId === null ? dir : pathsHere.get(paths[fileId]);
  const pack = fileId === null ? ownerByPath.get(folder) : owners[fileId];
  const items = sortRows(dir);
  body.innerHTML = `<div id="tree">${splitTiles(items, 0, 0, body.clientWidth - 40, body.clientHeight - 8)}</div>`;
  $('#below').innerHTML =
    `<span>Area by ${metric === 'lines' ? 'source lines' : 'file count'}</span><div class="legend">${legend()}</div>`;
  let html = `<h2>${esc(pick.name)}</h2>${pick.path ? pathRow(pick.path) : ''}`;
  const game = ownerByPath.get(pick.path.split('/').slice(0, -1).join('/'));
  const summary =
    rev === last &&
    (data.modules[pick.path] ||
      guide.places[pick.path] ||
      (groupOf[game] === 'games' && guide.gameFolders[pick.name]));
  if (summary) html += `<p>${esc(summary)}</p>`;
  if (fileId !== null) html += zoomFileButton(fileId);
  if (pack && graph()[pack])
    html += linkTo(pack, icon('map', 16) + 'Show ' + esc(pack) + ' on map' + icon('right', 14), 'browse');
  if (fileId !== null) {
    const edits = commits
      .slice(0, rev + 1)
      .map((c, i) => (c.changes.some(([id]) => id === fileId) ? i : -1))
      .filter((i) => i >= 0);
    html += `<p>${isSource[fileId] ? fmt(pick.lines) + ' source lines' : pick.path.includes('/vendor/') ? 'Vendored file' : 'Outside the source line count'}</p><h3>Changes ${badge(edits.length)}</h3>`;
    html += edits
      .reverse()
      .map((i) =>
        button(
          'commit',
          `<small>${dateText(i)} · ${sha(i)}</small><span>${esc(commits[i].title)}</span>`,
          `data-index="${i}"`,
          'change',
        ),
      )
      .join('');
  } else {
    html += `<p>${fmt(dir.files)} files · ${fmt(dir.lines)} source lines</p><h3>Contents ${badge(dir.kids.size)}</h3>`;
    html += [...dir.kids.values()]
      .sort((a, b) => b[metric] - a[metric] || a.name.localeCompare(b.name))
      .map((p) =>
        button(
          'entry',
          icon(p.id === -1 ? 'folder' : 'file', 15) +
            `<span>${esc(p.name)}</span><small>${fmt(p[metric])}</small>` +
            icon('right', 13),
          `data-path="${esc(p.path)}" data-id="${p.id}"`,
          'item',
        ),
      )
      .join('');
  }
  head(
    fileId !== null
      ? button('folder', icon('left', 14) + 'Contents', `data-path="${esc(folder)}"`)
      : 'Directory',
    html,
  );
}
let logMode = 'marks',
  baseline = null;
const delta = (n) => (n > 0 ? '+' + fmt(n) : n < 0 ? '−' + fmt(-n) : '0');
function logView() {
  const now = current(),
    before = commits[baseline ?? rev - 1];
  const lines = now.total.lines - (before?.total.lines || 0);
  const comparing = baseline !== null;
  const range = comparing ? Math.abs(rev - baseline) : 0;
  const log = logMode === 'marks' ? marks : commits.map((c, i) => ({ i, title: c.title }));
  const active = log.findLast((m) => m.i <= rev)?.i;
  $('#bar').innerHTML = tabs(
    { marks: 'Milestones ' + badge(marks.length), commits: 'All commits ' + badge(fmt(commits.length)) },
    logMode,
    'log',
  );
  if ($('.log')?.dataset.mode !== logMode)
    body.innerHTML = `<div class="log" data-mode="${logMode}">${log
      .map(({ i, title, body }) =>
        button(
          'commit',
          `<div class="logdate">${dateText(i, false)}<code>${sha(i)}</code></div><span class="pin"></span><div><strong>${esc(title)}</strong>${body ? `<p>${esc(body)}</p>` : ''}</div>${icon('right', 15)}`,
          `data-index="${i}" aria-pressed="${i === rev}" id="event${i}"`,
          'event',
        ),
      )
      .join('')}</div>`;
  $('#below').innerHTML =
    `<span>First-parent history · ${esc(data.branch)}</span><span>${fmt(rev + 1)} / ${fmt(commits.length)}</span>`;
  $('.log [aria-pressed=true]')?.setAttribute('aria-pressed', 'false');
  $('#event' + rev)?.setAttribute('aria-pressed', 'true');
  const el = $('#event' + active);
  if (el) $('.log').scrollTop = el.offsetTop - body.clientHeight * 0.38;
  const changes = Object.keys({ ...before?.stats, ...now.stats })
    .map((k) => [k, (now.stats[k]?.lines || 0) - (before?.stats[k]?.lines || 0)])
    .filter(([k, v]) => v || !before?.stats[k] || !now.stats[k])
    .sort((a, b) => Math.abs(b[1]) - Math.abs(a[1]));
  let html = `<h2>${dateText(rev)}</h2>${pathRow(sha(rev))}<p>${esc(now.title)}</p>
    ${comparing ? `<div class="compare"><code>${sha(baseline)} → ${sha(rev)}</code><small>${range ? fmt(range) + (range === 1 ? ' commit apart' : ' commits apart') : 'Choose another commit to compare'}</small></div>` : ''}
    <div class="metrics"><div><strong>${delta(lines)}</strong>Net lines</div><div><strong>${comparing ? delta(now.total.files - before.total.files) : fmt(now.changes.length)}</strong>${comparing ? 'Net files' : 'Files changed'}</div></div>
    ${button('map', icon('map') + 'View architecture' + icon('right', 14), '', 'browse')}
    ${button('compare', comparing ? icon('close') + 'Clear comparison' : icon('commit') + 'Compare from here', '', 'browse')}`;
  if (sha(rev) === 'ba76138' && baseline !== findRev('5ee3211'))
    html += button('split', icon('history') + 'Compare the full split', '', 'browse');
  if (changes.length)
    html +=
      `<h3>Package changes</h3>` +
      changes
        .map(([k, v]) =>
          now.stats[k]
            ? pkgRow(k, (!before?.stats[k] ? 'New · ' : '') + delta(v))
            : `<p>${esc(k)} removed · ${delta(v)}</p>`,
        )
        .join('');
  html +=
    '<h3>Files in this commit</h3>' +
    now.changes
      .map(([id, n]) =>
        n === null
          ? `<p class="removed">− ${esc(paths[id])}</p>`
          : button('entry', esc(paths[id]), `data-id="${id}"`, 'change'),
      )
      .join('');
  head(comparing ? 'Compare revisions' : 'Commit', html);
}
function tourView() {
  const t = guide.tours[tour];
  const [pkg, title, bodyText, file, line, symbol] = t.steps[step];
  const path = graph()[pkg].path + '/' + file;
  const location = path + ':' + line;
  const fileIndex = paths.indexOf(path);
  const fn = indexed() && byFile.get(fileIndex)?.find((f) => f.line === line);
  const calls = fn ? peerList(fn, 1) : [];
  $('#bar').innerHTML =
    picklist(
      'tour',
      guide.tours.map((t) => t.title),
      tour,
      'tour',
    ) + `<code>${sha(rev)}</code>`;
  body.innerHTML = `<div class="route">${t.steps
    .map(([p, name, , , , fn], i) =>
      button(
        'step',
        `<span class="num">${i + 1}</span>${illustration(groupOf[p])}<div><small>${esc(p)}</small><strong>${esc(name)}</strong></div><code>${esc(fn)}</code>${icon('right', 16)}`,
        `style="--tone:${pkgColor(p)}" aria-pressed="${i === step}" data-index="${i}"`,
        'segment',
      ),
    )
    .join('')}</div>`;
  const active = $('.segment[aria-pressed=true]');
  $('.route').scrollTop = active.offsetTop - body.clientHeight * 0.42;
  $('#below').innerHTML =
    `<span>Step ${step + 1} of ${t.steps.length}</span><div class="row">${button('step', icon('left', 15) + 'Previous', `data-index="${step - 1}" ${step ? '' : 'disabled'}`)}${step + 1 === t.steps.length ? button('nextTour', 'Next walkthrough' + icon('right', 15), '', 'cta') : button('step', 'Next' + icon('right', 15), `data-index="${step + 1}"`, 'cta')}</div>`;
  let html = `<h2>${esc(title)}</h2><p>${esc(bodyText)}</p>${linkTo(pkg, dot(pkgColor(pkg)) + esc(pkg) + ' on map' + icon('right', 15), 'browse')}<h3>Source</h3><code class="symbol">${esc(symbol)}</code>${pathRow(location)}`;
  if (fn) html += fnLink(fn, icon('branch', 16) + 'Explore calls' + icon('right', 14), 'browse explore');
  else html += zoomFileButton(fileIndex);
  html += button(
    'entry',
    icon('file', 16) + 'File history' + icon('right', 14),
    `data-id="${paths.indexOf(path)}"`,
    'browse',
  );
  if (calls.length) {
    html += `<h3>Calls ${badge(calls.length)}</h3><small>Resolved by Repograph</small>`;
    html += calls.map(([id]) => fnResult(definitions[id])).join('');
  }
  head('Walkthrough', html);
}

// The horizontal unit is one first-parent commit, including commits with no source changes.
const peak = Math.max(1, ...commits.map((c) => c.total.lines));
const ticks = [0, ...commits.flatMap((c, i) => (i && commits[i - 1].date !== c.date ? [i] : [])), last];
let chartWidth, chartHeight;
function chart() {
  const w = (chartWidth = track.clientWidth),
    h = (chartHeight = track.clientHeight);
  const x = (i) => +(8 + ((w - 16) * i) / Math.max(1, last)).toFixed(2),
    y = (n) => +(h - 21 - ((h - 30) * n) / peak).toFixed(2);
  const area = Object.values(palette)
    .map((color, j) => {
      const ys = commits.map((c) => y(c.totals.slice(j + 1).reduce((a, b) => a + b, 0)));
      const hi = commits.map((c, i) => x(i) + ',' + y(c.totals.slice(j).reduce((a, b) => a + b, 0)));
      return `<polygon points="${hi.join(' ')} ${ys
        .map((v, i) => x(i) + ',' + v)
        .reverse()
        .join(' ')}" fill="${color}" opacity=".68"/>`;
    })
    .join('');
  let prev = -1;
  const labels = ticks
    .filter((i) => {
      if (i === 0 || i === last || (x(i) - prev > Math.max(78, w / 9) && x(last) - x(i) > 90)) {
        prev = x(i);
        return true;
      }
      return false;
    })
    .map(
      (i) =>
        `<path d="M${x(i)} 8V${h - 19}" stroke="#858eaf" stroke-opacity=".23" stroke-dasharray="2 3"/><text x="${x(i)}" y="${h - 4}" text-anchor="${i === 0 ? 'start' : i === last ? 'end' : 'middle'}">${dateText(i, false)}</text>`,
    )
    .join('');
  const curve = commits.map((c, i) => x(i) + ',' + y(c.total.lines)).join(' ');
  $('#chart svg').innerHTML =
    labels +
    area +
    `<polyline points="${curve}" fill="none" stroke="#bdb2ff" stroke-width="1.6" stroke-linejoin="round"/><rect id="future" width="${w}" height="${h - 18}" fill="#0c101a" opacity=".72"/><line id="baseline" y1="2" y2="${h - 19}" stroke="#fbb46e" stroke-width="2" stroke-dasharray="4 2"/><g id="cursor"><path d="M0 2V${h - 19}" stroke="#e7e0ff" stroke-width="1.5"/><circle r="4.7" fill="#a58bff" stroke="#f6f3ff" stroke-width="2"/></g>`;
  updateTrack();
}
function updateTrack() {
  const w = chartWidth,
    h = chartHeight;
  const x = 8 + ((w - 16) * rev) / Math.max(1, last),
    y = h - 21 - ((h - 30) * current().total.lines) / peak;
  $('#cursor').setAttribute('transform', `translate(${x},0)`);
  $('#cursor circle').setAttribute('cy', y);
  $('#future').setAttribute('x', x);
  const baseX =
    view === 'history' && baseline !== null ? 8 + ((w - 16) * baseline) / Math.max(1, last) : -5;
  $('#baseline').setAttribute('x1', baseX);
  $('#baseline').setAttribute('x2', baseX);
  slider.value = rev;
  slider.setAttribute('aria-valuetext', dateText(rev) + ' ' + sha(rev));
  $('#date').textContent = dateText(rev);
  $('#hash').innerHTML = icon('commit', 16) + sha(rev);
  $('#size').textContent = fmt(current().total.lines);
  $('#count').textContent = fmt(rev + 1) + (rev ? ' commits' : ' commit');
  $('#latest').innerHTML = rev === last ? dot('#5ae3bc') + 'Latest' : 'Latest' + icon('last', 14);
  $('#latest').disabled = rev === last;
  $('[data-action=prev]').disabled = rev === 0;
  $('[data-action=next]').disabled = rev === last;
  $('#play').innerHTML = icon(timer ? 'pause' : 'play', 19);
  $('#play').setAttribute('aria-label', timer ? 'Pause history' : 'Play history');
}
function render(keep = false) {
  hideHint();
  const scrollPos = keep ? panel.scrollTop : 0,
    log = $('.log')?.scrollTop;
  if ((!nodes[selected] && !graph()[selected]) || !members(group()).length) selected = 'gg-engine';
  if (scope && (view !== 'map' || hierarchy.rev !== rev)) {
    const old = scope;
    resetDepth();
    if (view === 'map' && !timer) {
      const next = levels();
      scope =
        old.file != null
          ? next.fileNodes.get(old.file)
          : old.fn
            ? next.fileNodes.get(old.fn.file)
            : next.items.find((n) => n.path === old.path);
      if (!scope) scope = null;
    }
  }
  stage.dataset.view = view;
  $$('nav button').forEach((b) => b.setAttribute('aria-pressed', b.dataset.action === view));
  ({ map, files: fileView, history: logView, tour: tourView })[view]();
  if (keep && $('.log') && log != null) $('.log').scrollTop = log;
  panel.scrollTop = scrollPos;
  updateTrack();
}
function stop() {
  clearInterval(timer);
  timer = null;
}
function setRev(n, keep = false) {
  rev = Math.max(0, Math.min(last, n));
  if (view === 'tour' && rev !== tourRev) {
    view = 'map';
    selected = guide.tours[tour].steps[step][0];
  }
  render(keep);
}
function play() {
  if (timer) {
    stop();
    updateTrack();
    return;
  }
  if (rev === last) setRev(0);
  timer = setInterval(() => {
    const next = Math.min(last, rev + Math.max(1, Math.floor(last / 170)));
    if (next === last) stop();
    setRev(next);
  }, 145);
  updateTrack();
}
function fit() {
  zoom = 1;
  panX = panY = 0;
  transform();
}
function zoomTarget(target) {
  const b = target?.closest('[data-action]');
  if (b?.dataset.action === 'node')
    return levelFor(members(b.dataset.key).length === 1 ? members(b.dataset.key)[0] : b.dataset.key);
  if (b?.dataset.action === 'pkg') return levelFor(b.dataset.name);
  if (b?.dataset.action === 'level') return levels().items[b.dataset.id];
  if (!scope) return levelFor(selected);
  if (!scope.fn) return childrenHere()[0];
}
function scale(f, e) {
  const next = zoom * f;
  if (next >= 1.62 && f > 1 && !scope?.fn) {
    const node = zoomTarget(e?.target);
    if (node) return goLevel(node);
  }
  if (scope && next < 0.78 && f < 1) return goLevel(scope.parent);
  const prev = zoom;
  zoom = Math.max(0.7, Math.min(3.5, f * zoom));
  const r = body.getBoundingClientRect();
  const x = e ? e.clientX - r.left - r.width / 2 : 0;
  const y = e ? e.clientY - r.top - r.height / 2 : 0;
  panX = x + ((panX - x) * zoom) / prev;
  panY = y + ((panY - y) * zoom) / prev;
  transform();
}
function showPanel() {
  document.body.classList.remove('collapsed');
}
function selectPackage(name) {
  if (scope) resetDepth();
  selected = name;
  relation = 'deps';
  view = 'map';
  showPanel();
  render();
}
function openFolder(path, id = null) {
  folder = path;
  fileId = id;
  view = 'files';
  showPanel();
  render();
}
const dialog = $('dialog');
const modal = $('#modal');
function showModal(content) {
  modal.innerHTML = content;
  if (!dialog.open) dialog.showModal();
}
function find() {
  showModal(
    `<div class="modalbar">${icon('search', 21)}<input id="query" placeholder="Search packages, files, functions or commits" aria-label="Search packages, files, functions or commits" autocomplete="off">${control('close', 'close', 'Close')}</div><div id="results"></div>`,
  );
  const input = $('#query');
  input.oninput = () => {
    const term = input.value.trim().toLowerCase();
    const matches = (str) => str.toLowerCase().includes(term);
    const rows = Object.keys(graph())
      .filter((k) => matches(k))
      .sort()
      .map((k) => pkgRow(k, graph()[k].path));
    if (term) {
      if (indexed()) {
        const matches = definitions.filter((f) => f.search.includes(term));
        const rank = (f) =>
          f.name.toLowerCase() === term ||
          f.label.toLowerCase() === term ||
          f.location.toLowerCase() === term
            ? 0
            : f.name.toLowerCase().startsWith(term)
              ? 1
              : 2;
        matches.sort((a, b) => rank(a) - rank(b));
        rows.push(...matches.slice(0, 18).map(fnResult));
      }
      for (const id of inventory(rev).keys()) {
        if (
          rows.length < 55 &&
          (matches(paths[id]) || (rev === last && matches(data.modules[paths[id]] || '')))
        )
          rows.push(
            button(
              'entry',
              icon('file') + '<span>' + esc(paths[id]) + '</span>',
              `data-id="${id}"`,
              'item',
            ),
          );
      }
      for (let i = last; i >= 0 && rows.length < 70; i--) {
        if (matches(commits[i].sha + ' ' + commits[i].title + ' ' + commits[i].date))
          rows.push(
            button(
              'commit',
              icon('commit') + '<span>' + esc(sha(i) + ' · ' + commits[i].title) + '</span>',
              `data-index="${i}"`,
              'item',
            ),
          );
      }
    }
    $('#results').innerHTML = rows.join('') || '<p>No matches at this revision.</p>';
    $('#results').scrollTop = 0;
  };
  input.oninput();
  input.focus();
}
function about() {
  showModal(`<div class="modalbar"><h2>GGEngine Atlas</h2>${control('close', 'close', 'Close')}</div>
    <div class="notes">
    <code>${esc(data.branch)} · ${sha(last)} · ${dateText(last)}</code>
    <h3>How to read the map</h3>
    <p>An arrow points to a dependency. A number beside a label groups packages. Select the group to inspect its members. Key links show the main layers. All links include build and test edges. Direct neighbors separates individual dependents and dependencies of the selection. Dashed paths have no required normal dependency.</p>
    <p>The inspector lists every internal dependency for a package, including links inside groups. Optional, build and test labels come from Cargo manifests. Feature combinations are not resolved.</p>
    <h3>Explore code</h3>
    <p>Double-click a package or zoom in over it. Select a module or file, then choose a function. Filter the current level or use / to search by name or path:line. Zoom out to go up one level. Backspace retraces calls.</p>
    <p>${code ? fmt(definitions.length) + ' functions and tests · ' + fmt(code.edges.length) + ' call sites at ' + sha(last) + '. Repograph supplies direct static links. Guesses are omitted. Select a line number to read the source.' : 'Rebuild with Repograph installed to include functions and source.'}</p>
    ${code?.gaps.length ? '<p>Partial analysis · ' + esc(code.gaps.join(', ')) + '</p>' : ''}
    <h3>History and scale</h3>
    <p>Each step is one first-parent commit. The checkout has ${fmt(data.reachable)} reachable commits. The timeline uses ${fmt(commits.length)} steps and measures merges against their first parent. Dates are committer dates. The horizontal scale is commits, so busy dates take more space.</p>
    <p>Source lines count Rust, Slang and Luau, including tests, comments and blank lines. Vendor directories are excluded. File counts include every tracked file. Areas use the same colors as the map.</p>
    <p>In History, choose Compare from here, then select another revision. Net changes run from the pinned commit to the selected one, including when stepping backward.</p>
    <h3>Scope</h3>
    <p>Sizes, files and dependencies follow the selected revision. Package descriptions explain their purpose today. Walkthroughs trace control or data at ${guide.revision}. Repograph call lists show resolved static calls where available. Dynamic and generated calls can be absent.</p>
    <p>Use the left and right arrow keys to step through revisions. Press / to search. Drag the map to pan and use the wheel to zoom.</p>

    </div>`);
}
function message(text) {
  const n = $('#notice');
  n.textContent = text;
  n.classList.add('show');
  clearTimeout(message.timeout);
  message.timeout = setTimeout(() => n.classList.remove('show'), 2200);
}
async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    message('Copied');
  } catch {
    showModal(
      `<div class="modalbar"><input readonly value="${esc(text)}" aria-label="Copy this text">${control('close', 'close', 'Close')}</div>`,
    );
    $('#modal input').select();
  }
}
function act(b) {
  const { action: a, name, key, index, path, id, text } = b.dataset;
  if (a === 'play') return play();
  if (timer) {
    stop();
    updateTrack();
  }
  if (dialog.open) dialog.close();
  if (a in views) {
    if (scope) resetDepth();
    if (a !== view && a === 'files') {
      folder = '';
      fileId = null;
    }
    if (a === 'tour') rev = tourRev;
    showPanel();
    view = a;
    render();
    return;
  }
  switch (a) {
    case 'level':
      goLevel(levels().items[id]);
      break;
    case 'function':
      goFunction(+id);
      break;
    case 'codeFile':
      goLevel(levels().fileNodes.get(+id));
      break;
    case 'source':
      showSource(+id, b.dataset.fn, b.dataset.line);
      break;
    case 'page':
      pages[b.dataset.side] = +index;
      drawCalls();
      break;
    case 'backLevel':
      backLevel();
      break;
    case 'explore':
      goLevel(levelFor(name));
      break;
    case 'svg': {
      const link = document.createElement('a');
      link.href = URL.createObjectURL(new Blob([overview()], { type: 'image/svg+xml' }));
      link.download = 'GGEngine-' + sha(rev) + '.svg';
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 30000);
      break;
    }
    case 'collapse':
      document.body.classList.add('collapsed');
      break;
    case 'expand':
      showPanel();
      break;
    case 'pkg':
      selectPackage(name);
      break;
    case 'node':
      selectPackage(members(key).length === 1 ? members(key)[0] : key);
      break;
    case 'relation':
      relation = key;
      render(true);
      break;
    case 'copy':
      copyText(text);
      break;
    case 'folder':
      openFolder(path);
      break;
    case 'entry': {
      if (+id === -1) openFolder(path);
      else openFolder(paths[id].split('/').slice(0, -1).join('/'), +id);
      break;
    }
    case 'commit': {
      const wasLog = view === 'history' && !!b.closest('.log');
      if (!marks.some((m) => m.i === +index)) logMode = 'commits';
      view = 'history';
      showPanel();
      setRev(+index, wasLog);
      panel.scrollTop = 0;
      break;
    }
    case 'compare':
      baseline = baseline === null ? rev : null;
      render(true);
      break;
    case 'split':
      baseline = findRev('5ee3211');
      render(true);
      break;
    case 'log':
      logMode = key;
      render();
      break;
    case 'jump':
      setRev(+index);
      break;
    case 'latest':
      setRev(last);
      break;
    case 'prev':
      setRev(rev - 1);
      break;
    case 'next':
      setRev(rev + 1);
      break;
    case 'step':
      step = +index;
      showPanel();
      render();
      break;
    case 'nextTour':
      tour = (tour + 1) % guide.tours.length;
      step = 0;
      render();
      break;
    case 'focus':
      links = links === 'focus' ? 'key' : 'focus';
      fit();
      render();
      break;
    case 'in': {
      const next = zoomTarget();
      if (next) goLevel(next);
      else scale(1.2);
      break;
    }
    case 'out':
      if (scope && zoom <= 1) goLevel(scope.parent);
      else scale(1 / 1.2);
      break;
    case 'fit':
      fit();
      break;
    case 'find':
      find();
      break;
    case 'about':
      about();
      break;
  }
}
let drag = null,
  moved = false;
const tip = $('#tip');
function hideHint() {
  tip.hidden = true;
}
function hint(e, s) {
  tip.textContent = s;
  tip.hidden = false;
  tip.style.left = Math.max(6, Math.min(e.clientX + 12, innerWidth - tip.offsetWidth - 8)) + 'px';
  tip.style.top = Math.max(6, e.clientY - tip.offsetHeight - 16) + 'px';
}
let lastWheel = 0,
  settling = false;
body.addEventListener(
  'wheel',
  (e) => {
    if (view !== 'map' || (!e.ctrlKey && matchMedia('(pointer:coarse)').matches)) return;
    e.preventDefault();
    const now = performance.now();
    if (now - lastWheel > 155) settling = false;
    lastWheel = now;
    if (settling || !e.deltaY) return;
    hideHint();
    const old = scope;
    const units = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? body.clientHeight : 1;
    scale(Math.exp(-e.deltaY * units * (e.ctrlKey ? 0.011 : 0.0027)), e);
    if (old !== scope) settling = true;
  },
  { passive: false },
);
body.onpointerdown = (e) => {
  moved = false;
  if (view === 'map' && e.button === 0 && !(e.pointerType === 'touch' && zoom <= 1))
    drag = [e.clientX, e.clientY, panX, panY];
};
body.onpointermove = (e) => {
  if (drag) {
    const [x, y, a, b] = drag;
    if (!moved && Math.hypot(e.clientX - x, e.clientY - y) > 4) {
      moved = true;
      body.setPointerCapture(e.pointerId);
    }
    if (moved) {
      panX = a + e.clientX - x;
      panY = b + e.clientY - y;
      transform();
      hideHint();
    }
  } else if (e.pointerType !== 'touch') {
    const target = e.target.closest('[data-hint]');
    if (target) hint(e, target.dataset.hint);
    else hideHint();
  }
};
body.onpointerleave = hideHint;
document.onpointerup = document.onpointercancel = () => {
  drag = null;
};
document.onclick = (e) => {
  if (e.target === dialog) dialog.close();
  const b = e.target.closest('[data-action]');
  if (b && (!moved || !body.contains(b))) {
    const fromPanel = panel.contains(b);
    if (e.detail >= 2 && b.dataset.action === 'node') goLevel(zoomTarget(b));
    else act(b);
    if (matchMedia('(max-width:900px)').matches) {
      if (['node', 'entry', 'step', 'commit', 'expand'].includes(b.dataset.action) && !fromPanel)
        panel.scrollIntoView({ block: 'start' });
      if (
        fromPanel &&
        ['map', 'folder', 'focus', 'collapse', 'level', 'function', 'explore', 'codeFile'].includes(
          b.dataset.action,
        )
      )
        stage.scrollIntoView({ block: 'start' });
    }
  }
  moved = false;
};
document.onchange = (e) => {
  const { id, value } = e.target;
  if (['links', 'metric', 'tour'].includes(id)) {
    stop();
    if (id === 'links') {
      links = value;
      fit();
    }
    if (id === 'metric') metric = value;
    if (id === 'tour') {
      tour = +value;
      step = 0;
    }
    render();
    $('#' + id).focus();
  }
};
document.onkeydown = (e) => {
  if (dialog.open) {
    if (e.key === 'Enter' && e.target.id === 'query') $('#results button')?.click();
    if (e.key === 'ArrowDown' && e.target.id === 'query') $('#results button')?.focus();
    return;
  }
  if (e.target.matches('.level-search input')) {
    if (e.key === 'Enter') goLevel(childrenHere()[0]);
    return;
  }
  if (e.key === '/' || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k')) {
    e.preventDefault();
    stop();
    updateTrack();
    find();
  }
  if (e.target.matches('input, select') || e.metaKey || e.ctrlKey || e.altKey) return;
  if (view === 'map') {
    if (scope && (e.key === 'Backspace' || e.key === 'Escape')) {
      e.preventDefault();
      backLevel();
      return;
    }
    if (e.key === 'Enter' && e.target.matches('.node')) {
      e.preventDefault();
      goLevel(zoomTarget(e.target));
      return;
    }
    if (['+', '=', '-'].includes(e.key)) {
      e.preventDefault();
      $(e.key === '-' ? '[data-action=out]' : '[data-action=in]').click();
      return;
    }
  }
  if (['ArrowLeft', 'ArrowRight'].includes(e.key)) {
    e.preventDefault();
    stop();
    setRev(rev + (e.key === 'ArrowLeft' ? -1 : 1));
  }
};
slider.max = last;
slider.oninput = () => {
  stop();
  setRev(+slider.value);
};
slider.onpointermove = (e) => {
  const r = slider.getBoundingClientRect();
  const n = Math.max(0, Math.min(last, Math.round(((e.clientX - r.left - 8) / (r.width - 16)) * last)));
  hint(
    e,
    dateText(n) +
      '  ·  ' +
      sha(n) +
      '\n' +
      fmt(commits[n].total.lines) +
      ' lines  ·  ' +
      Object.keys(commits[n].packages).length +
      ' packages\n' +
      commits[n].title.slice(0, 130),
  );
};
slider.onpointerleave = hideHint;
$$('[data-i]').forEach((i) => (i.outerHTML = icon(i.dataset.i)));
$('nav').innerHTML = Object.entries(views)
  .filter(([k]) => k !== 'tour' || tourRev >= 0)
  .map(([k, v]) => button(k, icon(k) + v))
  .join('');
stage.insertAdjacentHTML('beforeend', button('expand', icon('left') + 'Details', '', 'expand'));
new ResizeObserver(() => {
  chart();
  if (view === 'files') fileView();
  else if (view === 'map' && scope) {
    if (scope.fn) drawCalls();
    else drawCells();
  } else if (view === 'map' && narrow !== matchMedia('(max-width:620px)').matches) map();
  else transform();
}).observe(body);
chart();
render();
