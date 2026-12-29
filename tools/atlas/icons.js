// Toolbar glyphs use a 24-unit grid.
const strokes = {
  export: 'M12 3V15M7 10L12 15L17 10M4 15V20H20V15',
  map: 'M12 8V12M5 16V12H19V16 M9 3H15V8H9Z M2 16H8V21H2Z M16 16H22V21H16Z',
  files: 'M3 4H11V13H3Z M3 16H11V20H3Z M14 4H21V9H14Z M14 12H21V20H14Z',
  history: 'M3 11A9 9 0 1 1 5 18 M3 5V11H9 M12 7V12L16 14',
  tour: 'M7 6H17A3 3 0 0 1 17 12H7A3 3 0 0 0 7 18H17 M7 6A2.5 2.5 0 1 1 2 6A2.5 2.5 0 1 1 7 6 M22 18A2.5 2.5 0 1 1 17 18A2.5 2.5 0 1 1 22 18',
  search: 'M17 10.5A6.8 6.8 0 1 1 3.4 10.5A6.8 6.8 0 1 1 17 10.5 M15.5 15.5L21 21',
  info: 'M22 12A10 10 0 1 1 2 12A10 10 0 1 1 22 12 M12 16.5V11H11 M12 7.5V7',
  close: 'M6 6L18 18M18 6L6 18',
  right: 'M9 5L16 12L9 19',
  left: 'M15 5L8 12L15 19',
  down: 'M5 9L12 16L19 9',
  arrow: 'M4 12H20M14 6L20 12L14 18',
  fit: 'M4 10V4H10M14 4H20V10M20 14V20H14M10 20H4V14',
  plus: 'M4 12H20M12 4V20',
  minus: 'M4 12H20',
  cube: 'M12 2L21 7V17L12 22L3 17V7Z M3 7L12 12L21 7M12 12V22',
  folder: 'M3 19V5H10L12 8H21V19Z',
  file: 'M5 3H14L19 8V21H5ZM14 3V8H19M9 13H15M9 17H15',
  commit: 'M8 12H2 M22 12H16 M16 12A4 4 0 1 1 8 12A4 4 0 1 1 16 12',
  filter:
    'M3 7H7M11 7H21M3 17H13M17 17H21M11 7A2 2 0 1 1 7 7A2 2 0 1 1 11 7M17 17A2 2 0 1 1 13 17A2 2 0 1 1 17 17',
  copy: 'M9 9H20V21H9Z M5 15H4V3H15V5',
  branch:
    'M6 3V15M6 21A3 3 0 1 0 6 15A3 3 0 1 0 6 21M18 9A3 3 0 1 0 18 3A3 3 0 1 0 18 9M18 9Q18 14 13 14T8 16',
  play: 'M7 4L20 12L7 20Z',
  pause: 'M6 5H9V19H6Z M15 5H18V19H15Z',
  clock: 'M21 12A9 9 0 1 1 3 12A9 9 0 1 1 21 12M12 7V12L15 14',
  last: 'M5 6L12 12L5 18M18 5V19',
  back: 'M20 12H4M10 6L4 12L10 18',
};
function icon(id, size = 17) {
  const fill = ['play', 'pause'].includes(id) ? 'currentColor' : 'none';
  return `<svg aria-hidden="true" width="${size}" height="${size}" viewBox="0 0 24 24" fill="${fill}" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="${strokes[id]}"/></svg>`;
}

// Each illustration is centered at the origin. Heights in the map run down the screen.
const ink = (d, fill = 'none', strength = 1, width = 1.4) =>
  `<path d="${d}" fill="${fill}" opacity="${strength}" stroke-width="${width}"/>`;
function slab(x, y, w, h, d) {
  return (
    `<g transform="translate(${x} ${y})">` +
    ink(`M${-w} 0L0 ${h}L0 ${h + d}L${-w} ${d}Z`, 'var(--left)') +
    ink(`M${w} 0L0 ${h}L0 ${h + d}L${w} ${d}Z`, 'var(--right)') +
    ink(`M${-w} 0L0 ${-h}L${w} 0L0 ${h}Z`, 'var(--top)') +
    '</g>'
  );
}
const orb = (x, y, r) => `<circle cx="${x}" cy="${y}" r="${r}" fill="var(--top)" stroke-width="1.6"/>`;
const layers = (n, w, h, gap, thick, y) =>
  Array.from({ length: n }, (_, i) => slab(0, y - i * gap, w, h, thick)).join('');
const art = {
  'gg-engine':
    layers(3, 32, 16, 11, 6, 7) +
    slab(0, -19, 15, 7.5, 4) +
    ink('M-9 -19L0 -23.5L9 -19L0 -14.5Z', 'var(--edge)') +
    ink('M-26 11V14M-22 13V16M-18 15V18M26 11V14M22 13V16M18 15V18', 'none', 0.9, 1),
  apps: [-5, 5]
    .map(
      (x, i) =>
        `<g transform="translate(${x} ${i ? 5 : -4}) skewY(-18)">` +
        ink('M-21 -15H20V15H-21Z', 'var(--right)') +
        ink('M-21 -15H20V-7H-21Z', 'var(--top)') +
        ink('M-17 -11H-16M-12 -11H-11M-7 -11H-6M-13 0H-1M-13 5H10') +
        '</g>',
    )
    .join(''),
  games:
    ink(
      'M-10 10L-17 18Q-24 24 -27 16Q-29 6 -23 -9Q-21 -16 -14 -16L-8 -14H8L14 -16Q21 -16 23 -9Q29 6 27 16Q24 24 17 18L10 10Z',
      'var(--left)',
    ) +
    ink(
      'M-10 6L-17 14Q-24 20 -27 12Q-28 1 -23 -12Q-21 -19 -14 -19L-8 -17H8L14 -19Q21 -19 23 -12Q28 1 27 12Q24 20 17 14L10 6Z',
      'var(--right)',
    ) +
    ink('M-19 -5H-8M-13.5 -10.5V.5', 'none', 1, 3) +
    orb(12, -3, 2.6) +
    orb(18, -9, 2.6) +
    ink('M-3 0H3'),
  cook:
    slab(0, -12, 23, 12, 25) +
    ink('M-12 -18L11 -6V4L16 1V-9L-7 -21Z', 'var(--edge)', 0.8) +
    ink('M-17 7L-9 11M-17 11L-12 13.5'),
  tools:
    '<g transform="skewY(-12)">' +
    ink('M-26 -20H21L26 -15V20H-21L-26 15Z', 'var(--left)') +
    ink('M-21 -15H26V20H-21Z', 'var(--right)') +
    ink('M-26 -20L-21 -15M-21 -9H26M-17 -12H-16M-12 -12H-11') +
    ink('M-12 -2L-5 4L-12 10M0 10H11', 'none', 1, 2.7) +
    '</g>',
  net:
    ink('M0 -15L-21 10L5 19L23 0L0 -15L5 19M-21 10L23 0', 'none', 0.84, 1.8) +
    orb(0, -15, 7) +
    orb(-21, 10, 6) +
    orb(5, 19, 5) +
    orb(23, 0, 6),
  content:
    slab(-5, -8, 21, 11, 22) +
    ink('M-26 -8L-4 -19L16 -8L-5 3Z', 'var(--left)') +
    ink('M-2 13L1 4L22 -17L28 -11L7 10Z', 'var(--top)') +
    ink('M1 4L7 10M17 -12L23 -6M4 7L20 -9M22 -17Q32 -18 28 -11'),
  api:
    ink('M-13 -18L-26 -13V11L-13 17ZM13 -18L26 -13V11L13 17Z', 'var(--left)') +
    ink('M-9 -6H10L4 -12M9 6H-10L-4 12', 'none', 1, 2.6),
  'gg-sim':
    [0, 60, 120]
      .map(
        (deg) => `<ellipse rx="28" ry="10" transform="rotate(${deg})" fill="none" stroke-width="1.7"/>`,
      )
      .join('') +
    orb(0, 0, 5) +
    orb(24, -5, 3.5),
  'gg-world':
    layers(2, 26, 13, 8, 4, 4) +
    ink('M-13 -10.5L13 2.5M0 -17L26 -4M13 -10.5L-13 2.5') +
    slab(-1, -15, 12, 6, 10) +
    slab(12, -5, 6, 3, 4),
  'gg-macros':
    ink(
      'M-12 -15L-26 -1L-12 13L-9 10L-20 -1L-9 -12ZM12 -15L26 -1L12 13L9 10L20 -1L9 -12Z',
      'var(--left)',
    ) + ink('M5 -20L-5 18', 'none', 1, 3),
  'gg-bvh':
    ink('M0 -15V-4L-19 6V13M0 -4L19 6V13M0 -4V15', 'none', 1, 2) +
    slab(0, -19, 10, 5, 9) +
    slab(-19, 8, 7, 3.5, 7) +
    slab(19, 8, 7, 3.5, 7) +
    slab(0, 14, 7, 3.5, 7),
  'gg-renderer':
    ink('M0 -25L-26 9L0 23Z', 'var(--left)') +
    ink('M0 -25L26 9L0 23Z', 'var(--right)') +
    ink(
      'M-26 9L13 -8L0 23L-13 -8L26 9L0 -1Z M-13 -8L0 -1L13 -8M-13 16L-6.5 -16L0 -1L6.5 -16L13 16L0 -1L-13 16Z',
      'none',
      0.96,
      1.15,
    ),
  'gg-gpu':
    Array.from({ length: 5 }, (_, i) =>
      [-1, 1]
        .map(
          (s) =>
            `<g transform="scale(${s} 1)">` +
            ink(`M${i * 4 + 3} ${13 - 2 * i}l7 3.5M${i * 4 + 3} ${-10 + 2 * i}l7 -3.5`, 'none', 1, 2) +
            '</g>',
        )
        .join(''),
    ).join('') +
    slab(0, -2, 23, 12, 6) +
    slab(0, -10, 13, 6.5, 8) +
    ink('M-7 -10L0 -13.5L7 -10L0 -6.5Z', 'var(--left)'),
  'gg-core':
    [-1, 1].map((s) => slab(11 * s, 0, 10, 5, 11)).join('') +
    slab(0, 6, 10, 5, 11) +
    slab(0, -11, 12, 6, 12),
  'gg-diag':
    ink('M0 -24L21 -12V12L0 24L-21 12V-12Z', 'var(--right)') +
    ink('M-26 1H-12L-6 -8L1 11L7 -5L12 1H26', 'none', 1, 2.5),
};
