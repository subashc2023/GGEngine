// File and symbol identities survive repeated names, overloads and recursion.
const code = data.code;
const definitions = (code?.functions || []).map(([file, line, end, name, owner, test, loose], id) => {
  const prefix = owner.split('::').at(-1);
  const label = prefix ? prefix + (paths[file].endsWith('.rs') ? '::' : '.') + name : name;
  const location = paths[file] + ':' + line;
  return {
    id,
    file,
    line,
    end,
    name,
    owner,
    test,
    loose,
    label,
    location,
    search: [owner + '::' + name, label, location].join(' ').toLowerCase(),
    incoming: new Map(),
    outgoing: new Map(),
  };
});
const byFile = new Map();
for (const f of definitions) {
  if (!byFile.has(f.file)) byFile.set(f.file, []);
  byFile.get(f.file).push(f);
}
for (const [from, to, line] of code?.edges || []) {
  const a = definitions[from].outgoing,
    b = definitions[to].incoming;
  if (!a.has(to)) {
    const sites = [];
    a.set(to, sites);
    b.set(from, sites);
  }
  a.get(to).push(line);
}
const indexed = () => rev === last && !!code;
const codePath = (id) =>
  !paths[id].includes('/vendor/') && /\.(rs|slang|luau|lua|py|js|ts)$/.test(paths[id]);
const basename = (path) => path.split('/').at(-1);
const fnLocation = (f) => basename(paths[f.file]) + ':' + f.line;
const fnColor = (f) => (owners[f.file] ? pkgColor(owners[f.file]) : palette[tools]);
const countLabel = (n, noun) => fmt(n) + ' ' + noun + (n === 1 ? '' : 's');
const fnIcon = '<span class="fn-icon">ƒ</span>';
const fnLink = (f, label, cls = 'item') => button('function', label, `data-id="${f.id}"`, cls);
const fnResult = (f) =>
  fnLink(
    f,
    fnIcon +
      '<span><code>' +
      esc(f.label) +
      '</code><small>' +
      esc(f.location) +
      '</small></span>' +
      icon('right', 14),
    'item fn-result',
  );

let hierarchy,
  scope = null,
  filter = '',
  trail = [],
  pages = [0, 0];

// Pair layer.rs with layer/* and keep mod.rs, lib.rs and main.rs as explicit files.
// Inline modules retain their qualified Repograph ownership inside the file.
function buildHierarchy() {
  const items = [],
    packages = new Map(),
    groups = new Map(),
    fileNodes = new Map();
  function make(kind, name, path, parent, extra = {}) {
    const node = {
      kind,
      name,
      path,
      parent,
      uid: items.length,
      children: new Map(),
      lines: 0,
      count: 0,
      files: 0,
      pkg: parent?.pkg,
      ...extra,
    };
    items.push(node);
    if (parent) parent.children.set(extra.fn?.id ?? path, node);
    return node;
  }
  const root = make('Repository', 'GGEngine', '', null);
  for (const [name, p] of Object.entries(graph())) {
    const group = groupOf[name];
    if (members(group).length > 1 && !groups.has(group))
      groups.set(group, make('Group', nodes[group][3], '#' + group, root, { group }));
    packages.set(name, make('Crate', name, p.path, groups.get(group) || root, { pkg: name }));
  }
  const sources = [...inventory(rev)].filter(([id]) => codePath(id));
  const dirs = new Set();
  for (const [id] of sources) {
    let path = paths[id];
    while (path.includes('/')) {
      path = path.slice(0, path.lastIndexOf('/'));
      dirs.add(path);
    }
  }
  for (const [id, lines] of sources) {
    const path = paths[id];
    let parent = packages.get(owners[id]) || root;
    if (parent === root && path.startsWith('tools/') && groups.has('tools')) parent = groups.get('tools');
    let dir = parent.group ? 'tools' : parent.path;
    let rest = path.slice(dir ? dir.length + 1 : 0).split('/');
    if (parent.pkg && rest[0] === 'src') {
      dir += '/src';
      rest.shift();
    }
    const name = rest.pop();
    if (name.endsWith('.rs') && dirs.has(path.slice(0, -3))) rest.push(name.slice(0, -3));
    for (const part of rest) {
      dir += (dir ? '/' : '') + part;
      const kind = dir.includes('/src/') && path.endsWith('.rs') ? 'Module' : 'Directory';
      parent = parent.children.get(dir) || make(kind, part, dir, parent);
    }
    const node = make('File', name, path, parent, { file: id });
    fileNodes.set(id, node);
    const fns = indexed() ? byFile.get(id) || [] : [];
    for (const f of fns)
      make(f.test ? 'Test' : 'Function', f.label, f.location, node, {
        fn: f,
        lines: f.end - f.line + 1,
        count: 1,
      });
    for (let p = node; p; p = p.parent) {
      p.lines += lines;
      p.files++;
      p.count += fns.length;
    }
  }
  return { rev, root, items, packages, groups, fileNodes };
}
function levels() {
  if (hierarchy?.rev !== rev) hierarchy = buildHierarchy();
  return hierarchy;
}
function levelFor(key) {
  const h = levels();
  return h.packages.get(key) || h.groups.get(key) || h.root;
}
function resetDepth() {
  scope = null;
  filter = '';
  trail = [];
  zoom = 1;
  panX = panY = 0;
}
function goLevel(node, follow = false) {
  if (!node) return;
  const old = scope;
  if (follow === 'call' && old?.fn && old !== node) trail.push(old);
  else if (!follow) trail = [];
  if (node.pkg) selected = node.pkg;
  else if (node.group) selected = node.group;
  scope = node === levels().root ? null : node;
  view = 'map';
  filter = '';
  pages = [0, 0];
  zoom = 1;
  panX = panY = 0;
  stop();
  render();
  if (!matchMedia('(prefers-reduced-motion: reduce)').matches) {
    const entering = node === old?.parent ? 1.06 : 0.93;
    body.animate(
      [
        { opacity: 0.45, transform: `scale(${entering})` },
        { opacity: 1, transform: 'scale(1)' },
      ],
      { duration: 185, easing: 'ease-out' },
    );
  }
}
function goFunction(id) {
  if (!indexed()) return;
  const f = definitions[id];
  goLevel(levels().fileNodes.get(f.file).children.get(f.id), 'call');
}
function backLevel() {
  if (trail.length) {
    goLevel(trail.pop(), 'back');
  } else if (scope) goLevel(scope.parent);
}
function updateBack() {
  const back = $('[data-action="backLevel"]');
  if (back) {
    back.title = trail.length ? 'Back to ' + trail.at(-1).name : 'Up one level';
    back.setAttribute('aria-label', back.title);
  }
}
function exploreButton(key, label) {
  return button(
    'explore',
    icon('branch', 16) + esc(label) + icon('right', 14),
    `data-name="${esc(key)}"`,
    'browse explore',
  );
}
function zoomFileButton(id) {
  if (!codePath(id)) return '';
  const n = byFile.get(id)?.length || 0;
  return button(
    'codeFile',
    fnIcon +
      (indexed()
        ? n
          ? 'Explore ' + countLabel(n, 'function')
          : 'Inspect file'
        : 'Open in architecture') +
      icon('right', 14),
    `data-id="${id}"`,
    'browse explore',
  );
}
function levelColor(n) {
  if (n.fn?.test || /(^|[/_])tests?(\.rs)?$/.test(n.path)) return '#ffb578';
  if (n.file != null) return '#82bfff';
  return n.pkg ? pkgColor(n.pkg) : palette[tools];
}
function nodeMeta(n) {
  if (n.fn) return 'L' + n.fn.line + ' · ' + countLabel(n.fn.incoming.size, 'caller');
  if (indexed()) return countLabel(n.count, 'function');
  return countLabel(n.lines, 'line');
}
function nodeHint(n) {
  return (
    (n.fn ? n.fn.label + '\n' + n.fn.location : n.path) +
    '\n' +
    nodeMeta(n) +
    (n.fn ? ' · ' + countLabel(n.fn.outgoing.size, 'callee') : '')
  );
}
function innerLabel(n) {
  const img = n.fn ? fnIcon : icon(n.kind === 'Crate' ? 'cube' : n.file != null ? 'file' : 'folder', 14);
  return img + '<code>' + esc(n.name) + '</code>';
}
function childrenHere() {
  const query = filter.trim().toLowerCase();
  return [...scope.children.values()]
    .filter((n) => !query || (n.fn ? n.fn.search : n.name.toLowerCase()).includes(query))
    .sort((a, b) => b.lines - a.lines || a.name.localeCompare(b.name));
}
// A square-root scale leaves small definitions large enough to target.
function partition(items, x, y, w, h) {
  if (!items.length) return '';
  if (items.length === 1) {
    const { node: n, weight } = items[0];
    const color = levelColor(n);
    const label = n.fn && w < n.name.length * 7.4 + 18 ? n.fn.name : n.name;
    const roomy = h > 78 && w > 96;
    const fs = roomy ? 14 : h > 32 && w > 85 ? 12 : 10;
    const pad = w > 75 ? 8 : 4;
    const wrap = label.length * fs * 0.61 > w - pad * 2 - 2 && h > (roomy ? 91 : 32);
    const meta =
      h > (wrap ? 54 : 41) && w > 65
        ? n.fn && w < 145
          ? 'L' + n.fn.line
          : w < 113 && indexed()
            ? fmt(n.count) + ' ƒ'
            : nodeMeta(n)
        : '';
    const symbol = roomy
      ? n.kind === 'Crate'
        ? illustration(groupOf[n.pkg])
        : n.fn
          ? fnIcon
          : icon(n.file != null ? 'file' : 'folder', 18)
      : '';
    const tint = Math.round(10 + Math.min(16, weight / 2));
    return button(
      'level',
      `${symbol}<code class="${wrap ? 'wrap' : ''}">${esc(label)}</code>${meta ? '<small>' + esc(meta) + '</small>' : ''}`,
      `data-id="${n.uid}" aria-label="${esc(n.name)} ${esc(nodeMeta(n))}" data-hint="${esc(nodeHint(n))}" style="left:${x}px;top:${y}px;width:${w}px;height:${h}px;--tone:${color};--tint:${tint}%;--fs:${fs}px;--pad:${pad}px"`,
      'cell',
    );
  }
  const sum = items.reduce((s, i) => s + i.weight, 0);
  let m = 1,
    acc = items[0].weight;
  while (m < items.length - 1 && acc + items[m].weight / 2 < sum / 2) acc += items[m++].weight;
  const f = acc / sum,
    a = items.slice(0, m),
    b = items.slice(m);
  return w > 2.55 * h
    ? partition(a, x, y, w * f, h) + partition(b, x + w * f, y, w * (1 - f), h)
    : partition(a, x, y, w, h * f) + partition(b, x, y + h * f, w, h * (1 - f));
}
function drawCells() {
  const items = childrenHere();
  const minWeight = items.length ? Math.max(1, Math.sqrt(items[0].lines) / 6) : 1;
  const weights = items.map((node) => ({ node, weight: Math.max(minWeight, Math.sqrt(node.lines)) }));
  const cells = partition(
    weights,
    0,
    0,
    Math.max(10, body.clientWidth - 36),
    Math.max(10, body.clientHeight - 6),
  );
  let empty = 'No matching entries.';
  if (!scope.children.size)
    empty =
      scope.file == null
        ? 'No source files here.'
        : indexed()
          ? 'Repograph found no functions in this file.'
          : code
            ? 'Function links are available at ' + sha(last) + '.'
            : 'Rebuild with Repograph to show functions.';
  body.innerHTML = cells
    ? '<div id="cells">' + cells + '</div>'
    : '<div class="empty-scope"><p>' +
      empty +
      '</p>' +
      (indexed() && scope.file != null
        ? sourceButton(scope.file)
        : rev !== last && code
          ? button('latest', 'Go to ' + sha(last), '', 'browse')
          : '') +
      '</div>';
  transform();
  const list = $('#child-list');
  if (indexed() && cells) connectTiles(items);
  if (list)
    list.innerHTML = items
      .slice()
      .sort((a, b) => (a.fn ? a.fn.line - b.fn.line : a.name.localeCompare(b.name)))
      .map((n) =>
        button(
          'level',
          innerLabel(n) +
            '<small>' +
            esc(n.fn ? 'L' + n.fn.line : indexed() ? fmt(n.count) + ' ƒ' : compact(n.lines)) +
            '</small>',
          `data-id="${n.uid}"`,
          'item member',
        ),
      )
      .join('');
  if (list) $('#child-total').textContent = fmt(items.length);
}
function scopeDetails() {
  const file = scope.file;
  const description =
    rev === last
      ? data.modules[scope.path] ||
        data.modules[scope.path + '.rs'] ||
        data.modules[scope.path + '/mod.rs']
      : '';
  const info = scope.kind === 'Crate' ? guide.roles[scope.pkg] : description;
  let html = `<h2>${esc(scope.name)}</h2>${scope.group ? '' : pathRow(scope.path)}
    ${info ? '<p>' + esc(info) + '</p>' : ''}
    <div class="metrics"><div><strong>${fmt(scope.lines)}</strong>Source lines</div>
    ${file == null ? '<div><strong>' + fmt(scope.files) + '</strong>Code files</div>' : ''}
    ${indexed() ? '<div><strong>' + fmt(scope.count) + '</strong>Functions</div>' : ''}</div>`;
  if (file != null) {
    if (indexed()) html += sourceButton(file);
    html += button(
      'entry',
      icon('clock', 15) + 'File history' + icon('right', 14),
      `data-id="${file}"`,
      'browse',
    );
  }
  if (file == null || indexed())
    html +=
      '<h3>' +
      (file != null ? 'Functions' : 'Contents') +
      ' <span class="badge" id="child-total"></span></h3><div id="child-list"></div>';
  head(scope.kind, html);
}
function scopeView() {
  const chain = [];
  for (let n = scope; n; n = n.parent) chain.unshift(button('level', esc(n.name), `data-id="${n.uid}"`));
  const search =
    scope.fn || !scope.children.size
      ? ''
      : `<label class="level-search">${icon('search', 14)}<input type="search" placeholder="Filter ${scope.file != null ? 'functions' : 'contents'}" value="${esc(filter)}" aria-label="Filter this level"></label>`;
  $('#bar').innerHTML =
    '<div class="crumbs">' +
    control('backLevel', 'back', 'Back') +
    chain.join(icon('right', 12)) +
    '</div>' +
    search;
  updateBack();
  $('.crumbs').scrollLeft = $('.crumbs').scrollWidth;
  const label = scope.fn
    ? 'Direct calls · Repograph'
    : scope.file == null
      ? 'Area by √ source lines'
      : 'Area by √ function length';
  $('#below').innerHTML =
    `<div class="zoom">${control('out', 'minus', 'Zoom out')}${button('fit', '100%', 'title="Reset zoom"')}${control('in', 'plus', 'Zoom in')}${control('fit', 'fit', 'Fit view')}</div>
  <div class="row scale-note">${scope.fn ? icon('branch', 15) : icon('files', 15)}${label}</div>` +
    button(
      'level',
      icon('left', 13) + 'Up',
      `data-id="${scope.parent.uid}" title="Up one level"`,
      'plain up',
    );
  if (scope.fn) {
    callView();
    return;
  }
  if (!scope.children.size) $('.scale-note').textContent = '';
  else if (indexed())
    $('.scale-note').innerHTML =
      `<span title="${label}">Hover for local calls</span> ${dot('#65dfc2')}Callers ${dot('#ffb46d')}Callees ${dot('#e697ff')}Both`;
  scopeDetails();
  drawCells();
  if (search)
    $('.level-search input').oninput = (e) => {
      filter = e.target.value;
      fit();
      drawCells();
    };
}

function peerList(f, side) {
  const list = [...(side === 0 ? f.incoming : f.outgoing)];
  return list.sort(([a, la], [b, lb]) =>
    side === 1 ? la[0] - lb[0] : definitions[a].location.localeCompare(definitions[b].location),
  );
}
function drawCalls() {
  const f = scope.fn;
  const w = body.clientWidth,
    h = body.clientHeight,
    cy = h / 2;
  const mobile = w < 560;
  const limit = Math.max(1, Math.floor((mobile ? (h - 244) / 2 : h - 64) / 51));
  const primary = fnColor(f);
  const mid = w / 2;
  const hub = Math.min(w * 0.25, 265);
  const card = mobile ? w * 0.76 : Math.min(w * 0.29, 342);
  let lines = '',
    labels = '';
  for (const side of [0, 1]) {
    const peers = peerList(f, side),
      incoming = side === 0;
    const lastPage = Math.max(0, Math.ceil(peers.length / limit) - 1);
    const page = (pages[side] = Math.min(pages[side], lastPage));
    const slice = peers.slice(page * limit, (page + 1) * limit);
    const inset = mobile ? 12 : 20;
    const x = incoming ? inset : w - card - inset;
    const y = mobile ? (incoming ? 0 : cy + 78) : 0;
    const height = mobile ? cy - 78 : h;
    const title = incoming ? 'Callers' : 'Callees';
    const pageButton = (delta, dir) =>
      button(
        'page',
        icon(dir, 14),
        `data-side="${side}" data-index="${page + delta}" aria-label="${delta < 0 ? 'Previous' : 'Next'} ${title.toLowerCase()}" ${page + delta < 0 || page + delta > lastPage ? 'disabled' : ''}`,
      );
    const pager = lastPage
      ? `<div class="pager">${pageButton(-1, 'left')}${page + 1}/${lastPage + 1}${pageButton(1, 'right')}</div>`
      : '';
    labels += `<div class="call-heading" style="top:${y}px;left:${x}px;width:${card}px"><strong>${title} ${badge(fmt(peers.length))}</strong>${pager}</div>`;
    const spacing = Math.min(68, (height - 44) / Math.max(1, slice.length));
    const start = y + (height + 34) / 2 - ((slice.length - 1) * spacing) / 2;
    if (!slice.length)
      labels += `<small class="no-peer" style="top:${start}px;left:${x}px;width:${card}px">None resolved</small>`;
    slice.forEach(([id, sites], i) => {
      const peer = definitions[id],
        tone = fnColor(peer),
        row = start + i * spacing;
      const a = incoming ? x + card : x;
      const b = mobile ? (incoming ? w * 0.83 : w * 0.17) : mid + (incoming ? -1 : 1) * (hub / 2);
      const mx = mobile ? (incoming ? w * 1.025 : -w * 0.025) : (a + b) / 2;
      const tip = b + (mobile ? 4 : -4);
      const path = incoming
        ? `M${a} ${row} C${mx} ${row} ${mx} ${cy} ${tip} ${cy}`
        : `M${b} ${cy} C${mx} ${cy} ${mx} ${row} ${a - 4} ${row}`;
      lines += `<path d="${path}" fill="none" stroke="${tone}" stroke-width="1.7" opacity=".72" marker-end="url(#tipArrow)"/>`;
      const hint =
        peer.label +
        '\n' +
        peer.location +
        '\n' +
        (incoming ? 'Calls here' : 'Called here') +
        ' · L' +
        sites.join(', ');
      const where = (owners[peer.file] || 'Scripts') + ' · ' + fnLocation(peer);
      labels += button(
        'function',
        `<span><code>${esc(peer.label)}</code><small>${esc(where)}</small></span>` +
          (id === f.id ? icon('history', 14) : sites.length > 1 ? badge('×' + sites.length) : ''),
        `data-id="${id}" data-hint="${esc(hint)}" style="left:${x}px;top:${row}px;width:${card}px;--tone:${tone}"`,
        'peer',
      );
    });
  }
  const art = illustration(groupOf[owners[f.file]] || 'tools');
  labels += button(
    'source',
    art + `<strong>${esc(f.label)}</strong><small>${esc(fnLocation(f))}</small>`,
    `data-id="${f.file}" data-fn="${f.id}" data-hint="View source · ${esc(f.location)}" style="width:${mobile ? w * 0.66 : hub}px;--tone:${primary}"`,
    'call-hub',
  );
  body.innerHTML = `<div id="call-map"><svg width="100%" height="100%" aria-hidden="true"><defs><marker id="tipArrow" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="5" markerHeight="5" orient="auto"><path d="M0 0L8 4L0 8Z" fill="#c7c3ec"/></marker></defs>${lines}</svg>${labels}</div>`;
  transform();
}
function sourceButton(file, fn, at) {
  if (!code?.sources[file]) return '';
  return button(
    'source',
    at ? 'L' + at : icon('file', 16) + 'View source' + icon('right', 14),
    `data-id="${file}" ${fn == null ? '' : 'data-fn="' + fn + '"'} ${at ? 'data-line="' + at + '" title="Open call site"' : ''}`,
    at ? 'site' : 'browse explore',
  );
}
function callView() {
  const f = scope.fn;
  drawCalls();
  const details = [0, 1]
    .map((side) => {
      const peers = peerList(f, side);
      const title = side === 0 ? 'Callers' : 'Callees';
      return (
        `<h3>${title} ${badge(fmt(peers.length))}</h3>` +
        peers
          .map(([id, sites]) => {
            const caller = side === 0 ? definitions[id] : f;
            const peer = definitions[id];
            return (
              '<div class="call-sites">' +
              fnLink(
                peer,
                dot(fnColor(peer)) + '<code>' + esc(peer.label) + '</code>' + icon('right', 14),
              ) +
              '<small>' +
              esc(owners[peer.file] || 'Scripts') +
              ' · ' +
              esc(fnLocation(peer)) +
              '</small><div>' +
              sites.map((line) => sourceButton(caller.file, caller.id, line)).join('') +
              '</div></div>'
            );
          })
          .join('')
      );
    })
    .join('');
  const gaps = f.loose ? '<p>' + countLabel(f.loose, 'unresolved reference') + ' omitted.</p>' : '';
  head(
    f.test ? 'Test · Repograph' : 'Function · Repograph',
    `
    <h2>${esc(f.label)}</h2>${pathRow(f.location)}
    <code class="owner">${esc(f.owner)}</code>
    ${sourceButton(f.file, f.id)}
    <div class="metrics"><div><strong>${fmt(f.incoming.size)}</strong>Callers</div><div><strong>${fmt(f.outgoing.size)}</strong>Callees</div><div><strong>${fmt(f.end - f.line + 1)}</strong>Lines</div></div>
    <small>Direct static calls. Select a line to open the call site.</small>${gaps}${details}`,
  );
}
async function showSource(file, fn, at) {
  const f = definitions[fn];
  showModal(
    `<div class="modalbar"><code>${esc(paths[file])}${at ? ':' + at : ''}</code>${control('close', 'close', 'Close')}</div><div class="source">Loading source…</div>`,
  );
  const pane = $('.source');
  try {
    const compressed = Uint8Array.from(atob(code.sources[file]), (c) => c.charCodeAt(0));
    const stream = new Blob([compressed]).stream().pipeThrough(new DecompressionStream('deflate'));
    const text = await new Response(stream).text();
    const start = f?.line || 1;
    const calls = new Map();
    for (const caller of f ? [f] : byFile.get(+file) || []) {
      for (const [id, sites] of caller.outgoing) {
        for (const line of sites) {
          if (!calls.has(line)) calls.set(line, new Set());
          calls.get(line).add(definitions[id]);
        }
      }
    }
    pane.innerHTML = text
      .split('\n')
      .slice(start - 1, f?.end)
      .map((s, i) => {
        const line = start + i;
        const links = [...(calls.get(line) || [])]
          .map((peer) => fnLink(peer, icon('arrow', 12) + esc(peer.label), 'inline-call'))
          .join('');
        return `<div class="source-row ${line === +at ? 'marked' : ''}"><span>${line}</span><code>${esc(s)}</code>${links}</div>`;
      })
      .join('');
    const mark = pane.querySelector('.marked');
    if (mark) pane.scrollTop = mark.offsetTop - pane.clientHeight * 0.36;
  } catch {
    pane.textContent =
      'Could not decompress this file. Open the atlas in a browser with DecompressionStream support.';
  }
}

// A tile owns all definitions below it. Highlight only links across visible
// siblings. Calls leaving this scope remain accessible from a function.
function connectTiles(items) {
  const cells = $$('#cells .cell');
  const owners = new Map();
  function collect(n, i) {
    if (n.fn) owners.set(n.fn.id, i);
    else for (const child of n.children.values()) collect(child, i);
  }
  items.forEach((n, i) => collect(n, i));
  const links = items.map(() => new Map());
  function add(i, j, dir) {
    links[i].set(j, (links[i].get(j) || 0) | dir);
  }
  for (const [id, i] of owners) {
    for (const target of definitions[id].outgoing.keys()) {
      const j = owners.get(target);
      if (j == null || j === i) continue;
      add(i, j, 2);
      add(j, i, 1);
    }
  }
  const container = $('#cells');
  function show(i) {
    container.classList.toggle('tracing', i != null && links[i].size > 0);
    cells.forEach((b, j) => {
      const direction = i == null ? 0 : links[i].get(j);
      b.classList.toggle('hot', i === j);
      if (direction) b.dataset.dir = direction;
      else delete b.dataset.dir;
    });
  }
  cells.forEach((cell, i) => {
    const incoming = [...links[i].values()].filter((d) => d & 1).length;
    const outgoing = [...links[i].values()].filter((d) => d & 2).length;
    cell.dataset.hint +=
      '\nVisible · ' + countLabel(incoming, 'caller') + ' · ' + countLabel(outgoing, 'callee');
    cell.onpointerenter = cell.onfocus = () => show(i);
    cell.onpointerleave = cell.onblur = () => show(null);
  });
}
