// SovEmu's display filters: the reference every client draws (docs/DISPLAY_FILTERS.md).
//
// GLSL ES 1.00, so WebGL 1 and OpenGL ES 2 compile it as it is; iOS translates it to Metal line
// for line. A client compiles one program per filter, with `#define FILTER <n>` before this
// source (no branch on the filter per pixel), and supplies above it:
//
//   vec3 frame(vec2 uv)   the decoded frame as RGB at `uv`, (0,0) the frame's top left and (1,1)
//                         its bottom right, sampled with LINEAR filtering and clamped to the edge
//   uniform vec2 sourceSize   the frame in pixels (256×224 for a SNES)
//   uniform vec2 outputSize   the picture on screen in device pixels
//   varying vec2 uv           this fragment's position in the frame, as for frame()
//
// and calls `vec3 filtered()` from main. Every filter is one pass over the screen with at most
// five reads of the frame per pixel, no render target of its own and no frame history: that is
// the cost limit a filter has to fit (a Fire TV Stick at 1080p is the device it is held to).

#define SHARP 0
#define SMOOTH 1
#define SCANLINES 2
#define CRT 3
#define LCD 4
#define COMPOSITE 5

// "Sharp bilinear": the centre of each frame pixel inside it, and a blend only in the last
// screen pixel before an edge, so every console pixel is a solid block of the same width at any
// scale (nearest neighbour at 5.6× makes some a screen pixel wider: shimmer when it scrolls).
vec2 sharp(vec2 p, vec2 size, vec2 scale) {
  vec2 texel = p * size;
  vec2 base = floor(texel);
  vec2 d = texel - base - 0.5;
  vec2 s = max(scale, 1.0);
  vec2 inside = 0.5 - 0.5 / s;
  return (base + (d - clamp(d, -inside, inside)) * s + 0.5) / size;
}

// The frame's scan lines: its rows, or half of them for a frame drawn at twice the lines (480i,
// a 3D core rendering at 2×): about 240 for NTSC, 288 for PAL.
float scanLines() {
  return sourceSize.y / max(1.0, floor(sourceSize.y / 240.0 + 0.5));
}

// How much of an effect drawn on a grid shows: none until each cell is `from` screen pixels, all
// of it from `to`. Below that the grid would alias into moiré, so the picture is left sharp.
float strength(float pixelsPerCell, float from, float to) {
  return clamp((pixelsPerCell - from) / (to - from), 0.0, 1.0);
}

vec3 filtered() {
  vec2 scale = outputSize / sourceSize;

#if FILTER == SMOOTH
  return frame(uv);

#elif FILTER == SCANLINES
  // Each line lit flat across most of its height, with a dark gap between lines.
  float lines = scanLines();
  vec3 color = frame(sharp(uv, sourceSize, scale));
  float y = fract(uv.y * lines);
  float gap = smoothstep(0.30, 0.50, abs(y - 0.5));
  float k = strength(outputSize.y / lines, 1.5, 3.0);
  return color * (1.0 + 0.15 * k) * (1.0 - 0.65 * k * gap);

#elif FILTER == CRT
  // Two neighbouring lines, each a beam whose height grows with its brightness (bright lines
  // bloom into the gap, dark ones leave it black), softer across than down, through an aperture
  // grille: each column of screen pixels favours one of red, green and blue.
  float lines = scanLines();
  float k = strength(outputSize.y / lines, 1.5, 3.0);
  float y = uv.y * lines - 0.5;
  float row = floor(y);
  float f = y - row;
  float x = sharp(uv, sourceSize, scale * 0.5).x;
  vec3 a = frame(vec2(x, (row + 0.5) / lines));
  vec3 b = frame(vec2(x, (row + 1.5) / lines));
  vec3 sa = mix(vec3(0.20), vec3(0.34), a);
  vec3 sb = mix(vec3(0.20), vec3(0.34), b);
  vec3 beams = a * exp(-f * f / (2.0 * sa * sa)) + b * exp(-(1.0 - f) * (1.0 - f) / (2.0 * sb * sb));
  float column = mod(floor(gl_FragCoord.x), 3.0);
  vec3 mask = vec3(0.75);
  if (column < 1.0) mask.r = 1.0; else if (column < 2.0) mask.g = 1.0; else mask.b = 1.0;
  vec3 crt = beams * mix(vec3(1.0), mask, k) * 1.7;
  return mix(frame(sharp(uv, sourceSize, scale)), crt, k);

#elif FILTER == LCD
  // A handheld's panel: each pixel a cell, with a thin darker line (the pixel's own colour,
  // dimmed) about one screen pixel wide around it.
  vec2 cell = fract(uv * sourceSize);
  vec2 edge = 1.0 / max(scale, 1.0);
  vec2 lit = smoothstep(vec2(0.0), edge, cell) * smoothstep(vec2(0.0), edge, 1.0 - cell);
  float k = strength(min(scale.x, scale.y), 2.0, 3.0);
  vec3 color = frame((floor(uv * sourceSize) + 0.5) / sourceSize);
  return color * (1.0 + 0.12 * k) * mix(1.0, mix(0.6, 1.0, min(lit.x, lit.y)), k);

#elif FILTER == COMPOSITE
  // A composite signal's narrow bandwidth, along each line only: brightness blurred over a pixel
  // either side (so a dithered checkerboard blends, as the games drew it to), colour over two.
  vec2 at = vec2(uv.x, sharp(uv, sourceSize, scale).y);
  float px = 1.0 / sourceSize.x;
  const mat3 toYiq = mat3(0.299, 0.596, 0.211, 0.587, -0.274, -0.523, 0.114, -0.322, 0.312);
  const mat3 toRgb = mat3(1.0, 1.0, 1.0, 0.956, -0.272, -1.106, 0.621, -0.647, 1.703);
  vec3 l2 = toYiq * frame(at - vec2(2.0 * px, 0.0));
  vec3 l1 = toYiq * frame(at - vec2(px, 0.0));
  vec3 c0 = toYiq * frame(at);
  vec3 r1 = toYiq * frame(at + vec2(px, 0.0));
  vec3 r2 = toYiq * frame(at + vec2(2.0 * px, 0.0));
  float luma = 0.25 * l1.x + 0.5 * c0.x + 0.25 * r1.x;
  vec2 chroma = 0.1 * (l2.yz + r2.yz) + 0.2 * (l1.yz + r1.yz) + 0.4 * c0.yz;
  return toRgb * vec3(luma, chroma);

#else
  return frame(sharp(uv, sourceSize, scale));
#endif
}
