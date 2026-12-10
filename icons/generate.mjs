#!/usr/bin/env node
/**
 * Writes the Lucide icons the apps draw, from one copy, so the web, Android and Apple TV apps draw
 * the same glyph in the same place.
 *
 * The web client draws Lucide through lucide-react; this folder pins lucide-static at the same
 * version (checked against SovEmu.Web's package-lock.json), and icons.json lists the icons the
 * native apps use, by Lucide's own names (lucide.dev/icons). Lucide is ISC licensed. own/ holds
 * the few SovEmu draws itself in Lucide's style (`wifi-alert`, `wifi-up`: the web's QualityChip).
 * `filled` names icons also drawn filled, as the web fills them with `fill-current` (the Play
 * buttons' play): `Lucide.PlayFilled`, `lucide-play-filled`.
 *
 * Usage, from this folder:
 *   npm ci
 *   node generate.mjs                 # clients are this repository's submodules
 *   node generate.mjs --clients <dir> # or checkouts of them in <dir> (SovEmu.Android, ...)
 *
 * Writes:
 *   SovEmu.Android/common/designsystem/.../ui/Lucide.kt
 *       `object Lucide`: an ImageVector per icon (`Lucide.Gamepad2`), each shape as path data
 *   SovEmu.iOS/Apps/Shared/Lucide.xcassets
 *       an image set per icon (`lucide-gamepad-2`): Lucide's SVG, kept as a vector and drawn as a
 *       template, so it takes the foreground colour
 *   SovEmu.iOS/Apps/Shared/Lucide.swift
 *       `enum Lucide` naming them (`Lucide.gamepad2`), for `LucideIcon` (Theme.swift)
 * Every output is generated: change icons.json (or the pinned version) and run this, never an output.
 */
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, '..');
const argIndex = process.argv.indexOf('--clients');
const clients = argIndex > 0 ? resolve(process.argv[argIndex + 1]) : repo;

const lucideDir = join(here, 'node_modules', 'lucide-static');
const version = JSON.parse(readFileSync(join(lucideDir, 'package.json'), 'utf8')).version;

// The web client's Lucide must be the same, or the apps would drift from it again.
const webLock = join(clients, 'SovEmu.Web', 'package-lock.json');
if (existsSync(webLock)) {
  const web = JSON.parse(readFileSync(webLock, 'utf8')).packages?.['node_modules/lucide-react']?.version;
  if (web && web !== version) {
    console.error(`SovEmu.Web draws lucide-react ${web}, this folder pins lucide-static ${version}: pin ${web} here.`);
    process.exit(1);
  }
}

const { icons: names, filled } = JSON.parse(readFileSync(join(here, 'icons.json'), 'utf8'));

/** A number as written in path data: no trailing zeros. */
const n = (v) => String(Number(Number(v).toFixed(3)));

/** An element's attributes, by name. */
function attrs(text) {
  const out = {};
  for (const [, k, v] of text.matchAll(/([\w-]+)="([^"]*)"/g)) out[k] = v;
  return out;
}

/** One of Lucide's shapes as path data, drawn the way its SVG element is. */
function pathOf(tag, a) {
  switch (tag) {
    case 'path':
      return a.d;
    case 'line':
      return `M${n(a.x1)} ${n(a.y1)}L${n(a.x2)} ${n(a.y2)}`;
    case 'polyline':
    case 'polygon': {
      const p = a.points.trim().split(/[\s,]+/).map(Number);
      let d = `M${n(p[0])} ${n(p[1])}`;
      for (let i = 2; i < p.length; i += 2) d += `L${n(p[i])} ${n(p[i + 1])}`;
      return tag === 'polygon' ? `${d}z` : d;
    }
    case 'circle':
    case 'ellipse': {
      const rx = Number(a.rx ?? a.r);
      const ry = Number(a.ry ?? a.r);
      const cx = Number(a.cx ?? 0);
      const cy = Number(a.cy ?? 0);
      return (
        `M${n(cx - rx)} ${n(cy)}a${n(rx)} ${n(ry)} 0 1 0 ${n(2 * rx)} 0` +
        `a${n(rx)} ${n(ry)} 0 1 0 ${n(-2 * rx)} 0`
      );
    }
    case 'rect': {
      const x = Number(a.x ?? 0);
      const y = Number(a.y ?? 0);
      const w = Number(a.width);
      const h = Number(a.height);
      const r = Math.min(Number(a.rx ?? a.ry ?? 0), w / 2, h / 2);
      if (!r) return `M${n(x)} ${n(y)}h${n(w)}v${n(h)}h${n(-w)}z`;
      const arc = (dx, dy) => `a${n(r)} ${n(r)} 0 0 1 ${n(dx)} ${n(dy)}`;
      return (
        `M${n(x + r)} ${n(y)}h${n(w - 2 * r)}${arc(r, r)}v${n(h - 2 * r)}${arc(-r, r)}` +
        `h${n(-(w - 2 * r))}${arc(-r, -r)}v${n(-(h - 2 * r))}${arc(r, -r)}z`
      );
    }
    default:
      throw new Error(`Lucide shape <${tag}> is not handled`);
  }
}

/** An icon: its SVG as Lucide ships it, and its shapes as path data. */
function load(name) {
  const own = join(here, 'own', `${name}.svg`);
  const file = existsSync(own) ? own : join(lucideDir, 'icons', `${name}.svg`);
  if (!existsSync(file)) throw new Error(`No Lucide icon "${name}" in lucide-static ${version}, nor in own/`);
  const svg = readFileSync(file, 'utf8');
  const body = svg.slice(svg.indexOf('>', svg.indexOf('<svg')) + 1, svg.lastIndexOf('</svg>'));
  const paths = [...body.matchAll(/<(\w+)\s([^>]*?)\/?>/g)].map(([, tag, a]) => pathOf(tag, attrs(a)));
  return { name, svg, body: body.trim(), paths };
}

const icons = [
  ...names.map(load),
  ...filled.map((name) => {
    if (!names.includes(name)) throw new Error(`"${name}" is filled but not in icons`);
    return { ...load(name), name: `${name}-filled`, filled: true };
  }),
];
const pascal = (name) => name.split('-').map((p) => p[0].toUpperCase() + p.slice(1)).join('');
const camel = (name) => pascal(name)[0].toLowerCase() + pascal(name).slice(1);

const header = (comment) =>
  `${comment} Generated by icons/generate.mjs in SovEmu from lucide-static ${version} (ISC licence,\n` +
  `${comment} https://lucide.dev), the version SovEmu.Web draws: change icons.json there and run it,\n` +
  `${comment} never this file.\n`;

// ---- Android: an ImageVector per icon, stroked on Lucide's 24 by 24 grid. ----

/** A Kotlin string literal, split with `+` where it would pass the line limit (100). */
function kotlinString(d, indent) {
  // The quotes and the `,` or ` +` after it; a continued piece sits 4 further in.
  if (d.length <= 100 - indent.length - 3) return `"${d}"`;
  const room = 100 - indent.length - 4 - 4;
  const parts = [];
  let rest = d;
  while (rest.length > room) {
    let cut = rest.lastIndexOf(' ', room - 1);
    if (cut <= 0) cut = room - 1;
    parts.push(rest.slice(0, cut + 1));
    rest = rest.slice(cut + 1);
  }
  parts.push(rest);
  return parts.map((p, i) => (i ? `${indent}    "${p}"` : `"${p}"`)).join(' +\n');
}

function kotlinIcon(icon) {
  const fn = icon.filled ? 'filled' : 'icon';
  const single = `        ${fn}(${icon.paths.map((d) => `"${d}"`).join(', ')})`;
  const body =
    single.length <= 100
      ? single
      : `        ${fn}(\n${icon.paths.map((d) => `            ${kotlinString(d, '            ')},`).join('\n')}\n        )`;
  return `    val ${pascal(icon.name)}: ImageVector by lazy {\n${body}\n    }\n`;
}

const kotlin = `package media.sovereign.sovemu.ui

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.unit.dp

${header('//')}// The icons the apps draw, stroked on a 24×24 grid as Lucide draws them; tinted by Icon(), like any
// vector. The Apple TV app draws the same ones (SovEmu.iOS, Lucide.xcassets).
object Lucide {
    private fun icon(vararg paths: String): ImageVector = build(paths, fill = false)

    /** Filled as well as stroked, as the web's fill-current. */
    private fun filled(vararg paths: String): ImageVector = build(paths, fill = true)

    private fun build(paths: Array<out String>, fill: Boolean): ImageVector = ImageVector.Builder(
        defaultWidth = 24.dp,
        defaultHeight = 24.dp,
        viewportWidth = 24f,
        viewportHeight = 24f,
    )
        .apply {
            for (d in paths) {
                addPath(
                    pathData = addPathNodes(d),
                    fill = if (fill) SolidColor(Color.Black) else null,
                    stroke = SolidColor(Color.Black),
                    strokeLineWidth = 2f,
                    strokeLineCap = StrokeCap.Round,
                    strokeLineJoin = StrokeJoin.Round,
                )
            }
        }
        .build()

${icons.map(kotlinIcon).join('\n')}}
`;

// ---- iOS: an image set per icon, and the enum naming them. ----

const assetsDir = join(clients, 'SovEmu.iOS', 'Apps', 'Shared', 'Lucide.xcassets');
const info = { info: { author: 'xcode', version: 1 } };

/** Lucide's SVG for an asset catalog: black strokes (a template takes only the shape). */
const assetSvg = (icon) =>
  `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" ` +
  `fill="${icon.filled ? '#000000' : 'none'}" ` +
  `stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">\n` +
  `  ${icon.body.replace(/\n\s*/g, '\n  ')}\n</svg>\n`;

const swift = `${header('//')}// The icons the apps draw, as Lucide names them (lucide.dev/icons), each an image set in
// Lucide.xcassets. Drawn by \`LucideIcon\` (Theme.swift).

/// A Lucide icon in Lucide.xcassets.
enum Lucide: String, CaseIterable, Sendable {
${icons.map((i) => `    case ${camel(i.name)} = "lucide-${i.name}"`).join('\n')}
}
`;

// ---- Write them. ----

function write(path, text) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, text);
}

const android = join(clients, 'SovEmu.Android');
if (existsSync(android)) {
  write(
    join(android, 'common/designsystem/src/main/kotlin/media/sovereign/sovemu/ui/Lucide.kt'),
    kotlin,
  );
  console.log(`Android: ${icons.length} icons`);
}

const ios = join(clients, 'SovEmu.iOS');
if (existsSync(ios)) {
  rmSync(assetsDir, { recursive: true, force: true });
  write(join(assetsDir, 'Contents.json'), `${JSON.stringify(info, null, 2)}\n`);
  for (const icon of icons) {
    const set = join(assetsDir, `lucide-${icon.name}.imageset`);
    write(join(set, `${icon.name}.svg`), assetSvg(icon));
    write(
      join(set, 'Contents.json'),
      `${JSON.stringify(
        {
          images: [{ filename: `${icon.name}.svg`, idiom: 'universal' }],
          ...info,
          properties: { 'preserves-vector-representation': true, 'template-rendering-intent': 'template' },
        },
        null,
        2,
      )}\n`,
    );
  }
  write(join(ios, 'Apps', 'Shared', 'Lucide.swift'), swift);
  console.log(`iOS: ${icons.length} icons`);
}
