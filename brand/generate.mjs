#!/usr/bin/env node
/**
 * Draws SovEmu's mark once and writes every size and format each client takes.
 *
 * The mark is Sovereign's shield outline (sovereign-shield.svg, copied from Sovereign.Design) with
 * an 8-bit S in place of Sovereign's S: 5 by 7 pixels, each a slightly rounded square. The icon is
 * the mark in white on SovEmu's blue (#4169E1, the web client's accent). The wordmark is "Sov" and
 * "Emu" in Inter Bold (fonts/, SIL OFL), outlined, so no output depends on a font being installed.
 *
 * Usage, from this folder:
 *   npm ci
 *   node generate.mjs                 # clients are this repository's submodules
 *   node generate.mjs --clients <dir> # or checkouts of them in <dir> (SovEmu.Android, ...)
 *
 * Writes:
 *   brand/sovemu-mark.svg, sovemu-icon.svg (rounded tile), sovemu-icon-square.svg (full bleed),
 *   brand/sovemu-wordmark.svg ("Sov" white, "Emu" in the accent, for dark backgrounds),
 *   brand/png/                     the icon as PNG at store and general sizes
 *   SovEmu.Web/public/             favicon.svg, apple-touch-icon.png, sovemu-mark.svg (the brand mark)
 *   SovEmu.Docs/public/            favicon.svg (the mark, blue on light browsers, white on dark) with
 *                                  favicon-light.svg and favicon-dark.svg, the apps' icon as
 *                                  apple-touch-icon.png, and sovemu-mark.svg (the brand mark, next to
 *                                  the name in the header), and link-preview.png (the 1200 by 630
 *                                  picture a link to the site shows in a chat or a social post)
 *   SovEmu.Android/common/...      the launcher icon's foreground (and themed layer) and its
 *                                  background, the TV banner (mark and name), and the design system's mark
 *   SovEmu.iOS/Apps/Mobile/Assets.xcassets   the app icon and the mark
 *   SovEmu.iOS/Apps/TV/Assets.xcassets       the Apple TV icon (layered), the Top Shelf images and the mark
 * Every output is generated: change this file or sovereign-shield.svg, never an output.
 */
import { mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { deflateSync } from 'node:zlib';
import { Resvg } from '@resvg/resvg-js';
import opentype from 'opentype.js';

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, '..');
const argIndex = process.argv.indexOf('--clients');
const clients = argIndex > 0 ? resolve(process.argv[argIndex + 1]) : repo;

const BLUE = '#4169E1';
const WHITE = '#FFFFFF';
/** A coordinate as written out: two decimals at most. */
const n = (v) => Number(v.toFixed(2));

// The mark's box: the shield's, 282 by 366.
const W = 282;
const H = 366;

// Sovereign's shield ring: its outer and inner contours, even-odd, and where it sits in the box.
const shieldSvg = readFileSync(join(here, 'sovereign-shield.svg'), 'utf8');
const ring = /\sd="([^"]+)"/.exec(shieldSvg)[1];
const [, ringX, ringY] = /translate\(([-\d.]+),([-\d.]+)\)/.exec(shieldSvg).map(Number);

// The pixel S: 5 by 7 cells of 25 units, each pixel 23 units with corners rounded by 2.5,
// centred where Sovereign's S sits.
const S = ['.###.', '#...#', '#....', '.###.', '....#', '#...#', '.###.'];
const CELL = 25;
const PIXEL = 23;
const RADIUS = 2.5;
const S_X = 79.5;
const S_Y = 88.5;

function roundedSquare(x, y, size, r) {
  const e = size - 2 * r;
  return (
    `M${n(x + r)} ${n(y)}h${n(e)}a${r} ${r} 0 0 1 ${r} ${r}v${n(e)}a${r} ${r} 0 0 1 -${r} ${r}` +
    `h-${n(e)}a${r} ${r} 0 0 1 -${r} -${r}v-${n(e)}a${r} ${r} 0 0 1 ${r} -${r}z`
  );
}
const letter = S.flatMap((row, r) =>
  [...row].flatMap((ch, c) => (ch === '#' ? [roundedSquare(S_X + c * CELL, S_Y + r * CELL, PIXEL, RADIUS)] : [])),
).join('');


// The name, outlined from Inter Bold: "Sov" and "Emu" as two paths, so each takes its colour.
const inter = opentype.parse(readFileSync(join(here, 'fonts', 'Inter-Bold.ttf')).buffer);
const CAP = inter.tables.os2.sCapHeight / inter.unitsPerEm;
/**
 * `text` at `size` with its baseline at (x, y): its path data, and where the pen ends. One glyph per
 * character, kerned, without shaping: opentype.js cannot apply some of Inter's substitution
 * tables, and plain Latin letters need none. `tracking` adds that much space after each glyph (a
 * negative value tightens large type, as CSS's letter-spacing does).
 */
function outline(text, x, y, size, tracking = 0) {
  const scale = size / inter.unitsPerEm;
  const glyphs = [...text].map((ch) => inter.charToGlyph(ch));
  let pen = x;
  const parts = glyphs.map((glyph, i) => {
    // Written out command by command: opentype.js's own compact form runs numbers together.
    const data = glyph
      .getPath(pen, y, size)
      .commands.map((c) => {
        if (c.type === 'Z') return 'Z';
        if (c.type === 'Q') return `Q${n(c.x1)} ${n(c.y1)} ${n(c.x)} ${n(c.y)}`;
        if (c.type === 'C') return `C${n(c.x1)} ${n(c.y1)} ${n(c.x2)} ${n(c.y2)} ${n(c.x)} ${n(c.y)}`;
        return `${c.type}${n(c.x)} ${n(c.y)}`;
      })
      .join('');
    pen += glyph.advanceWidth * scale + tracking;
    if (i + 1 < glyphs.length) pen += inter.getKerningValue(glyph, glyphs[i + 1]) * scale;
    return data;
  });
  return { d: parts.join(''), end: pen };
}
/** "Sov" and "Emu" at `size`, the baseline at (x, y): their path data, and the whole width. */
function name(x, y, size) {
  const sov = outline('Sov', x, y, size);
  const emu = outline('Emu', sov.end, y, size);
  return { sov: sov.d, emu: emu.d, width: emu.end - x };
}

/** The mark's shapes in one colour, in the 282 by 366 box. */
const markShapes = (fill) =>
  `<path fill="${fill}" fill-rule="evenodd" transform="translate(${ringX} ${ringY})" d="${ring}"/>` +
  `<path fill="${fill}" d="${letter}"/>`;

const svg = (w, h, body, title) =>
  `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">` +
  `<title>${title}</title>${body}</svg>\n`;

/** The icon: the mark centred on the blue, on a 512 square, rounded or full bleed. */
const icon = (rounded) =>
  svg(
    512,
    512,
    `<rect width="512" height="512"${rounded ? ' rx="112"' : ''} fill="${BLUE}"/>` +
      `<g transform="translate(${(512 - W) / 2} ${(512 - H) / 2})">${markShapes(WHITE)}</g>`,
    'SovEmu',
  );

const mark = (fill) => svg(W, H, markShapes(fill), 'SovEmu');

function write(path, data) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, data);
  console.log(`wrote ${path.replace(`${clients}/`, '').replace(`${repo}/`, '')}`);
}

/**
 * A PNG of an SVG at `size` pixels square. `opaque` drops the alpha channel, which App Store and
 * home-screen icons must not have: resvg renders RGBA, so the pixels are re-encoded as RGB.
 */
function png(svgText, size, opaque = false) {
  const rendered = new Resvg(svgText, { fitTo: { mode: 'width', value: size } }).render();
  if (!opaque) return rendered.asPng();
  const { width, height, pixels } = rendered;
  const raw = Buffer.alloc((width * 3 + 1) * height);
  for (let y = 0; y < height; y++) {
    raw[y * (width * 3 + 1)] = 0;
    for (let x = 0; x < width; x++) {
      const from = (y * width + x) * 4;
      const to = y * (width * 3 + 1) + 1 + x * 3;
      raw[to] = pixels[from];
      raw[to + 1] = pixels[from + 1];
      raw[to + 2] = pixels[from + 2];
    }
  }
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data]);
    const length = Buffer.alloc(4);
    length.writeUInt32BE(data.length);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(body));
    return Buffer.concat([length, body, crc]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8; // bit depth
  header[9] = 2; // colour type: RGB
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header),
    chunk('IDAT', deflateSync(raw)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}
const CRC_TABLE = Array.from({ length: 256 }, (_, k) => {
  let c = k;
  for (let i = 0; i < 8; i++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
function crc32(buffer) {
  let c = 0xffffffff;
  for (const byte of buffer) c = CRC_TABLE[(c ^ byte) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

/**
 * An Android VectorDrawable of the mark, scaled by `scale` and placed at (x, y) on a `vw` by `vh`
 * canvas, over `backdrop` (VectorDrawable elements, from androidBackdrop) when there is one.
 */
function androidVector({ width, height, vw, vh, x, y, scale, backdrop, fill, comment }) {
  return `<?xml version="1.0" encoding="utf-8"?>
<!-- ${comment}
     Generated by SovEmu's brand/generate.mjs: change that, never this file. -->
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="${width}dp"
    android:height="${height}dp"
    android:viewportWidth="${vw}"
    android:viewportHeight="${vh}">
${backdrop ?? ''}    <group android:translateX="${n(x)}" android:translateY="${n(y)}" android:scaleX="${scale}" android:scaleY="${scale}">
        <group android:translateX="${ringX}" android:translateY="${ringY}">
            <path android:fillColor="${fill}" android:fillType="evenOdd" android:pathData="${ring}" />
        </group>
        <path android:fillColor="${fill}" android:pathData="${letter}" />
    </group>
</vector>
`;
}

// The masters.
{
  // Cap height 100, with room for the round letters' overshoot above and below it.
  const size = 100 / CAP;
  const pad = 4;
  const { sov, emu, width } = name(pad, 100 + pad, size);
  write(
    join(here, 'sovemu-wordmark.svg'),
    svg(Math.ceil(width + 2 * pad), 100 + 2 * pad, `<path fill="${WHITE}" d="${sov}"/><path fill="${BLUE}" d="${emu}"/>`, 'SovEmu'),
  );
}
const roundedIcon = icon(true);
const squareIcon = icon(false);
write(join(here, 'sovemu-mark.svg'), mark(WHITE));
write(join(here, 'sovemu-icon.svg'), roundedIcon);
write(join(here, 'sovemu-icon-square.svg'), squareIcon);
// Store listings and anything else that wants a bitmap: full-bleed squares (stores and launchers
// apply their own corners), and the rounded tile for everywhere else.
for (const size of [1024, 512, 192, 180, 114]) {
  write(join(here, 'png', `sovemu-icon-square-${size}.png`), png(squareIcon, size, true));
}
for (const size of [512, 192]) write(join(here, 'png', `sovemu-icon-${size}.png`), png(roundedIcon, size));

// Web: the favicon, the home-screen icon, and the brand mark in the accent (sign-in, the corner).
const web = join(clients, 'SovEmu.Web', 'public');
write(join(web, 'favicon.svg'), roundedIcon);
write(join(web, 'apple-touch-icon.png'), png(squareIcon, 180, true));
write(join(web, 'sovemu-mark.svg'), mark(BLUE));


// The apps' icons and TV banners (Android's and Apple's alike) are the apps' own look behind the
// mark: their dark surface with the server's built-in Screens background (from its SVG source)
// over it, its lines 1.6 times as strong as on a full screen so they show at icon sizes.
const APP_BACKGROUND = 'screens';
const SURFACE = '#0B0D12';
const BACKGROUND_STRENGTH = 1.6;
const backgroundShapes = readFileSync(
  join(repo, 'SovEmu.Backend', 'artwork', 'backgrounds', `${APP_BACKGROUND}.svg`),
  'utf8',
)
  .replace(/^[\s\S]*?<svg[^>]*>/, '')
  .replace(/<\/svg>\s*$/, '')
  .replace(/<title>[\s\S]*?<\/title>/, '')
  .replace(/(stroke-opacity|fill-opacity)="([\d.]+)"/g, (_, key, v) => `${key}="${n(Math.min(1, v * BACKGROUND_STRENGTH))}"`);
/** The surface with the background over it, covering `w` by `h` (its 1920 by 1080 cropped to the middle). */
function appBackdrop(w, h) {
  const k = Math.max(w / 1920, h / 1080);
  return (
    `<rect width="${w}" height="${h}" fill="${SURFACE}"/>` +
    `<g transform="translate(${n((w - 1920 * k) / 2)} ${n((h - 1080 * k) / 2)}) scale(${n(k)})" fill="none">${backgroundShapes}</g>`
  );
}
/**
 * The same backdrop as VectorDrawable elements, covering `w` by `h`: the surface, then the
 * background's outlined rounded rectangles (the only shape it draws), each a stroked path.
 */
function androidBackdrop(w, h) {
  const k = Math.max(w / 1920, h / 1080);
  const strokeWidth = /stroke-width="([\d.]+)"/.exec(backgroundShapes)[1];
  const attr = (tag, key) => new RegExp(`\\s${key}="([^"]+)"`).exec(tag)?.[1];
  const rects = [...backgroundShapes.matchAll(/<rect\b[^>]*>/g)].map(([tag]) => {
    const [x, y, rw, rh, rx] = ['x', 'y', 'width', 'height', 'rx'].map((key) => Number(attr(tag, key) ?? 0));
    const r = Math.min(rx, rw / 2, rh / 2);
    const d =
      `M${x + r},${y}h${rw - 2 * r}a${r},${r} 0 0 1 ${r},${r}v${rh - 2 * r}a${r},${r} 0 0 1 -${r},${r}` +
      `h-${rw - 2 * r}a${r},${r} 0 0 1 -${r},-${r}v-${rh - 2 * r}a${r},${r} 0 0 1 ${r},-${r}z`;
    return `        <path android:strokeColor="${attr(tag, 'stroke')}" android:strokeAlpha="${attr(tag, 'stroke-opacity') ?? 1}" android:strokeWidth="${strokeWidth}" android:pathData="${d}" />\n`;
  });
  return (
    `    <path android:fillColor="${SURFACE}" android:pathData="M0,0h${w}v${h}h-${w}z" />\n` +
    `    <group android:translateX="${n((w - 1920 * k) / 2)}" android:translateY="${n((h - 1080 * k) / 2)}" android:scaleX="${n(k)}" android:scaleY="${n(k)}">\n` +
    rects.join('') +
    '    </group>\n'
  );
}
// Android. The adaptive icon's foreground: the mark 54dp high, centred on the 108dp canvas, inside
// the 66dp safe zone every launcher mask keeps. It is also the themed (monochrome) layer.
const android = join(clients, 'SovEmu.Android', 'common');
const fgScale = 54 / H;
write(
  join(android, 'feature/src/main/res/drawable/ic_launcher_foreground.xml'),
  androidVector({
    width: 108,
    height: 108,
    vw: 108,
    vh: 108,
    x: (108 - W * fgScale) / 2,
    y: (108 - H * fgScale) / 2,
    scale: n(fgScale),
    fill: WHITE,
    comment: 'SovEmu\'s mark, 54dp high in the adaptive icon\'s 108dp canvas, inside its 66dp safe zone. Also the themed (monochrome) layer.',
  }),
);
// The adaptive icon's background: the backdrop, on the 108dp canvas (as the iPhone's icon).
write(
  join(android, 'feature/src/main/res/drawable/ic_launcher_background.xml'),
  `<?xml version="1.0" encoding="utf-8"?>
<!-- The adaptive icon's background (108dp): the apps' dark surface and the Screens background, as the iPhone's icon.
     Generated by SovEmu's brand/generate.mjs: change that, never this file. -->
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="108dp"
    android:height="108dp"
    android:viewportWidth="108"
    android:viewportHeight="108">
${androidBackdrop(108, 108)}</vector>
`,
);
// The Android TV home screen's banner, 320 by 180dp: the mark and the name on the backdrop ("Emu"
// in the accent, as the wordmark on dark), centred together, as the Apple TV's Top Shelf.
{
  const markH = 100;
  const scale = markH / H;
  const gap = 14;
  const textSize = 48;
  const probe = name(0, 0, textSize);
  const left = (320 - (W * scale + gap + probe.width)) / 2;
  const baseline = 90 + (textSize * CAP) / 2;
  const { sov, emu } = name(left + W * scale + gap, baseline, textSize);
  const vector = androidVector({
    width: 320,
    height: 180,
    vw: 320,
    vh: 180,
    x: left,
    y: (180 - markH) / 2,
    scale: n(scale),
    backdrop: androidBackdrop(320, 180),
    fill: WHITE,
    comment: 'The Android TV home screen\'s banner (320×180dp): SovEmu\'s mark and name on the apps\' backdrop.',
  }).replace(
    '</vector>',
    `    <path android:fillColor="${WHITE}" android:pathData="${sov}" />\n    <path android:fillColor="${BLUE}" android:pathData="${emu}" />\n</vector>`,
  );
  write(join(android, 'feature/src/main/res/drawable/banner.xml'), vector);
}
// The design system's mark, for the brand next to "SovEmu": white, tinted where it is drawn.
write(
  join(android, 'designsystem/src/main/res/drawable/sovemu_mark.xml'),
  androidVector({
    width: 24,
    height: n((24 * H) / W),
    vw: W,
    vh: H,
    x: 0,
    y: 0,
    scale: 1,
    fill: WHITE,
    comment: 'SovEmu\'s mark, for the brand next to its name (Brand.kt tints it).',
  }),
);

// iOS: the app icon (one 1024 image, opaque; iOS applies the corners; the mark over the background) and the mark as a template
// image, tinted where it is drawn.
const assets = join(clients, 'SovEmu.iOS', 'Apps', 'Mobile', 'Assets.xcassets');
const json = (value) => `${JSON.stringify(value, null, 2)}\n`;
write(join(assets, 'Contents.json'), json({ info: { author: 'xcode', version: 1 } }));
write(
  join(assets, 'AppIcon.appiconset', 'AppIcon.png'),
  png(svg(512, 512, appBackdrop(512, 512) + `<g transform="translate(${(512 - W) / 2} ${(512 - H) / 2})">${markShapes(WHITE)}</g>`, 'SovEmu'), 1024, true),
);
write(
  join(assets, 'AppIcon.appiconset', 'Contents.json'),
  json({
    images: [{ filename: 'AppIcon.png', idiom: 'universal', platform: 'ios', size: '1024x1024' }],
    info: { author: 'xcode', version: 1 },
  }),
);
write(join(assets, 'SovEmuMark.imageset', 'SovEmuMark.svg'), mark('#000000'));
write(
  join(assets, 'SovEmuMark.imageset', 'Contents.json'),
  json({
    images: [{ filename: 'SovEmuMark.svg', idiom: 'universal' }],
    info: { author: 'xcode', version: 1 },
    properties: { 'preserves-vector-representation': true, 'template-rendering-intent': 'template' },
  }),
);

// tvOS: the app icon is a layered stack (the backdrop behind, the mark in front, so the home screen's
// parallax lifts the mark), at 400 by 240 points (@1x and @2x) and 1280 by 768 for the App Store;
// the Top Shelf images show the mark and the name on the backdrop, laid out as Android TV's banner (the same drawing). The
// TV's catalogue has the mark as on iOS.
const tvAssets = join(clients, 'SovEmu.iOS', 'Apps', 'TV', 'Assets.xcassets');
const brand = join(tvAssets, 'App Icon & Top Shelf Image.brandassets');
/** The surface and the background, `w` by `h`. */
const tvBack = (w, h) => svg(w, h, appBackdrop(w, h), 'SovEmu');
/** The mark, 60% of the height, centred on a clear `w` by `h` layer. */
function tvFront(w, h) {
  const scale = (0.6 * h) / H;
  return svg(
    w,
    h,
    `<g transform="translate(${n((w - W * scale) / 2)} ${n((0.4 * h) / 2)}) scale(${n(scale)})">${markShapes(WHITE)}</g>`,
    'SovEmu',
  );
}
/** The mark and the name on the backdrop ("Emu" in the accent, as the wordmark on dark), centred together, laid out as Android TV's 320×180 banner. */
function tvShelf(w, h) {
  const k = h / 180;
  const markH = 100 * k;
  const scale = markH / H;
  const gap = 14 * k;
  const textSize = 48 * k;
  const left = (w - (W * scale + gap + name(0, 0, textSize).width)) / 2;
  const { sov, emu } = name(left + W * scale + gap, h / 2 + (textSize * CAP) / 2, textSize);
  return svg(
    w,
    h,
    appBackdrop(w, h) +
      `<g transform="translate(${n(left)} ${n((h - markH) / 2)}) scale(${n(scale)})">${markShapes(WHITE)}</g>` +
      `<path fill="${WHITE}" d="${sov}"/><path fill="${BLUE}" d="${emu}"/>`,
    'SovEmu',
  );
}
const xcode = { author: 'xcode', version: 1 };
write(join(tvAssets, 'Contents.json'), json({ info: xcode }));
write(join(tvAssets, 'SovEmuMark.imageset', 'SovEmuMark.svg'), mark('#000000'));
write(
  join(tvAssets, 'SovEmuMark.imageset', 'Contents.json'),
  json({
    images: [{ filename: 'SovEmuMark.svg', idiom: 'universal' }],
    info: xcode,
    properties: { 'preserves-vector-representation': true, 'template-rendering-intent': 'template' },
  }),
);
/** An image set of `draw(w, h)` at each of `scales` (1 or 2) of a `w` by `h` point image. */
function tvImageSet(dir, w, h, scales, draw, opaque) {
  const images = scales.map((s) => {
    const filename = `${s}x.png`;
    write(join(dir, filename), png(draw(w * s, h * s), w * s, opaque));
    return { filename, idiom: 'tv', scale: `${s}x` };
  });
  write(join(dir, 'Contents.json'), json({ images, info: xcode }));
}
/** A layered icon of `w` by `h` points: the mark in front, the blue behind. */
function tvStack(dir, w, h, scales) {
  write(join(dir, 'Contents.json'), json({ info: xcode, layers: [{ filename: 'Front.imagestacklayer' }, { filename: 'Back.imagestacklayer' }] }));
  for (const [layer, draw, opaque] of [['Front', tvFront, false], ['Back', tvBack, true]]) {
    write(join(dir, `${layer}.imagestacklayer`, 'Contents.json'), json({ info: xcode }));
    tvImageSet(join(dir, `${layer}.imagestacklayer`, 'Content.imageset'), w, h, scales, draw, opaque);
  }
}
tvStack(join(brand, 'App Icon.imagestack'), 400, 240, [1, 2]);
tvStack(join(brand, 'App Icon - App Store.imagestack'), 1280, 768, [1]);
tvImageSet(join(brand, 'Top Shelf Image.imageset'), 1920, 720, [1, 2], tvShelf, true);
tvImageSet(join(brand, 'Top Shelf Image Wide.imageset'), 2320, 720, [1, 2], tvShelf, true);
write(
  join(brand, 'Contents.json'),
  json({
    assets: [
      { filename: 'App Icon - App Store.imagestack', idiom: 'tv', role: 'primary-app-icon', size: '1280x768' },
      { filename: 'App Icon.imagestack', idiom: 'tv', role: 'primary-app-icon', size: '400x240' },
      { filename: 'Top Shelf Image Wide.imageset', idiom: 'tv', role: 'top-shelf-image-wide', size: '2320x720' },
      { filename: 'Top Shelf Image.imageset', idiom: 'tv', role: 'top-shelf-image', size: '1920x720' },
    ],
    info: xcode,
  }),
);

// Docs: the brand mark, as the apps draw their corner, and the apps' icon for home screens (the
// mark 50% of the height on the apps' backdrop, as the adaptive icon's 54dp of 108).
/** The apps' icon, full bleed on a 512 square: the mark, half its height, on the backdrop. */
function appIcon() {
  const scale = 256 / H;
  return svg(
    512,
    512,
    appBackdrop(512, 512) +
      `<g transform="translate(${n((512 - W * scale) / 2)} ${n((512 - H * scale) / 2)}) scale(${n(scale)})">${markShapes(WHITE)}</g>`,
    'SovEmu',
  );
}
/**
 * The brand mark alone, transparent, centred on a square (a tab draws its icon square), with
 * `style` (a style that colours it), if any, before the shapes.
 */
// The link preview: 1200 by 630, the size chats and social sites show a link's picture at. The apps'
// backdrop, its lines softer than on an icon so the type stands out, lit blue behind the corner
// where the mark and the name sit; under them what SovEmu is, and along the bottom the site.
const LINK_PREVIEW_W = 1200;
const LINK_PREVIEW_H = 630;
const LINK_PREVIEW_MARGIN = 80;
const LINK_PREVIEW_HEADLINE = ['Your console games, streamed', 'to every screen in the house.'];
const LINK_PREVIEW_FOOTER = 'Self-hosted  /  Free software  /  ';
const LINK_PREVIEW_SITE = 'sovemu.com';
const MUTED = '#9FB0D8';
function linkPreview() {
  const w = LINK_PREVIEW_W;
  const h = LINK_PREVIEW_H;
  const left = LINK_PREVIEW_MARGIN;
  const k = Math.max(w / 1920, h / 1080);
  const backdrop =
    `<defs><radialGradient id="glow" cx="0.15" cy="0.2" r="0.6"><stop offset="0" stop-color="${BLUE}" stop-opacity="0.25"/>` +
    `<stop offset="1" stop-color="${BLUE}" stop-opacity="0"/></radialGradient></defs>` +
    `<rect width="${w}" height="${h}" fill="${SURFACE}"/>` +
    `<g opacity="0.55" transform="translate(${n((w - 1920 * k) / 2)} ${n((h - 1080 * k) / 2)}) scale(${n(k)})" fill="none">${backgroundShapes}</g>` +
    `<rect width="${w}" height="${h}" fill="url(#glow)"/>`;

  // The mark and the name, top left: the mark 70 high, the name's capitals centred on it.
  const markH = 70;
  const markTop = 70;
  const nameSize = 44;
  const markScale = markH / H;
  const { sov, emu } = name(left + W * markScale + 18, markTop + markH / 2 + (nameSize * CAP) / 2, nameSize);
  const corner =
    `<g transform="translate(${left} ${markTop}) scale(${n(markScale)})">${markShapes(WHITE)}</g>` +
    `<path fill="${WHITE}" d="${sov}"/><path fill="${BLUE}" d="${emu}"/>`;

  // What SovEmu is, two lines of 68, tightened as large type is.
  const headlineSize = 68;
  const headline = LINK_PREVIEW_HEADLINE.map(
    (line, i) => `<path fill="${WHITE}" d="${outline(line, left, 266 + i * 74, headlineSize, -1.5).d}"/>`,
  ).join('');

  // Along the bottom, in the muted blue, then the site in white.
  const footerSize = 28;
  const baseline = h - 70 - footerSize * 0.2;
  const footer = outline(LINK_PREVIEW_FOOTER, left, baseline, footerSize);
  const site = outline(LINK_PREVIEW_SITE, footer.end, baseline, footerSize);
  const bottom = `<path fill="${MUTED}" d="${footer.d}"/><path fill="${WHITE}" d="${site.d}"/>`;

  return svg(w, h, backdrop + corner + headline + bottom, 'SovEmu: your console games, streamed to every screen in the house');
}

const squareMark = (fill, style = '') => {
  const x = (H - W) / 2;
  return svg(H, H, `${style}<g transform="translate(${n(x)} 0)">${markShapes(fill)}</g>`, 'SovEmu');
};
const docs = join(clients, 'SovEmu.Docs', 'public');
// The favicon: the mark alone, so it is the tab's own colour behind it, in the blue on a light
// browser and in white on a dark one, where the blue would sink. favicon.svg switches by itself
// (a style for the colour scheme); favicon-light and -dark are the two fixed, for browsers that
// read the page's media query instead of the icon's.
write(
  join(docs, 'favicon.svg'),
  squareMark(BLUE, `<style>path{fill:${BLUE}}@media (prefers-color-scheme: dark){path{fill:${WHITE}}}</style>`),
);
write(join(docs, 'favicon-light.svg'), squareMark(BLUE));
write(join(docs, 'favicon-dark.svg'), squareMark(WHITE));
// Home screens want an opaque tile: the apps' icon.
write(join(docs, 'apple-touch-icon.png'), png(appIcon(), 180, true));
// The brand mark in the accent, alone, next to the two-tone name in the header (as the apps' corner).
write(join(docs, 'sovemu-mark.svg'), mark(BLUE));
// The picture a link to the site shows in a chat or a social post (its og:image).
write(join(docs, 'link-preview.png'), png(linkPreview(), LINK_PREVIEW_W, true));

// The Amazon Appstore's listing (Fire TV), in brand/store/amazon/, uploaded by hand. Its rules
// (developer.amazon.com/docs/app-submission/add-store-listing-information.html): icons of 114 and
// 512 square, no rounded corners; the Fire TV icon, 1280 by 720, opaque, its subject inside the
// middle 882 by 448 (badges cover the rest); the Fire TV background, 1920 by 1080, opaque, no logo
// or title, its subject on the right inside 1214 by 830; screenshots, 3 to 10, 1920 by 1080, opaque;
// and an optional promotional image, 1024 by 500, legible at 300 by 146, text 50 from each edge.
const amazon = join(here, 'store', 'amazon');
/**
 * The mark and the name side by side, fitted inside `boxW` by `boxH` and centred at (cx, cy): the
 * TV banner's layout (the mark 100, a gap of 14, the name 48), scaled.
 */
function markAndName(cx, cy, boxW, boxH) {
  const unitW = 100 * (W / H) + 14 + name(0, 0, 48).width;
  const k = Math.min(boxW / unitW, boxH / 100);
  const markH = 100 * k;
  const scale = markH / H;
  const textSize = 48 * k;
  const left = cx - (unitW * k) / 2;
  const { sov, emu } = name(left + W * scale + 14 * k, cy + (textSize * CAP) / 2, textSize);
  return (
    `<g transform="translate(${n(left)} ${n(cy - markH / 2)}) scale(${n(scale)})">${markShapes(WHITE)}</g>` +
    `<path fill="${WHITE}" d="${sov}"/><path fill="${BLUE}" d="${emu}"/>`
  );
}
/** The apps' backdrop, `w` by `h`, lit blue around (gx, gy) (fractions of the width and height). */
const litBackdrop = (w, h, gx, gy) =>
  `<defs><radialGradient id="glow" cx="${gx}" cy="${gy}" r="0.6"><stop offset="0" stop-color="${BLUE}" stop-opacity="0.3"/>` +
  `<stop offset="1" stop-color="${BLUE}" stop-opacity="0"/></radialGradient></defs>` +
  appBackdrop(w, h) +
  `<rect width="${w}" height="${h}" fill="url(#glow)"/>`;
for (const size of [114, 512]) write(join(amazon, `icon-${size}.png`), png(appIcon(), size, true));
// The Fire TV icon: the banner, its mark and name filling 90% of the safe area.
write(
  join(amazon, 'fire-tv-icon-1280x720.png'),
  png(svg(1280, 720, litBackdrop(1280, 720, 0.5, 0.5) + markAndName(640, 360, 882 * 0.9, 448 * 0.9), 'SovEmu'), 1280, true),
);
// The Fire TV background: the backdrop alone, lit on the right, where its subject belongs.
write(
  join(amazon, 'fire-tv-background-1920x1080.png'),
  png(svg(1920, 1080, litBackdrop(1920, 1080, 0.72, 0.45), 'SovEmu'), 1920, true),
);
// The promotional image: the mark and the name, large, over one line of what SovEmu is.
{
  const w = 1024;
  const h = 500;
  const lineSize = 40;
  const line = 'Your console games, on every screen.';
  const lineW = outline(line, 0, 0, lineSize, -0.5).end;
  write(
    join(amazon, 'promo-1024x500.png'),
    png(
      svg(
        w,
        h,
        litBackdrop(w, h, 0.5, 0.4) +
          markAndName(w / 2, 200, w - 2 * 120, 170) +
          `<path fill="${MUTED}" d="${outline(line, (w - lineW) / 2, 390, lineSize, -0.5).d}"/>`,
        'SovEmu',
      ),
      w,
      true,
    ),
  );
}
// Screenshots: the docs' Android TV pictures, in the listing's order, made opaque (Amazon refuses
// transparency) on the apps' surface. Every game in them is SovEmu.Proofs' fictional library, so
// the listing shows the app as a family uses it without showing anyone else's game or artwork.
// The folder is emptied first, so a picture dropped from the list leaves the listing too.
const AMAZON_SCREENSHOTS = [
  'android-tv-home',
  'android-tv-game-panel',
  'android-tv-player',
  'android-tv-player-menu',
  'android-tv-filter-preview',
  'android-tv-load-state',
  'android-tv-systems',
  'android-tv-system',
  'android-tv-sign-in-phone',
];
rmSync(join(amazon, 'screenshots'), { recursive: true, force: true });
AMAZON_SCREENSHOTS.forEach((shot, i) => {
  const source = readFileSync(join(clients, 'SovEmu.Docs', 'public', 'screenshots', `${shot}.png`)).toString('base64');
  write(
    join(amazon, 'screenshots', `${i + 1}-${shot.replace('android-tv-', '')}.png`),
    png(
      svg(1920, 1080, `<rect width="1920" height="1080" fill="${SURFACE}"/><image width="1920" height="1080" href="data:image/png;base64,${source}"/>`, 'SovEmu'),
      1920,
      true,
    ),
  );
});
