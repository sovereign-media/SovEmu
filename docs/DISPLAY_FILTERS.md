# Display filters

How every client draws the game's picture: one choice per user per system, kept on the server, and
the same shader in the web client, Android and iOS. Like [CONTROLLERS.md](CONTROLLERS.md), this is
a contract: change it, [display-filters.glsl](display-filters.glsl) and every client together.

## The filters

| GraphQL | Label | What it draws | Reads per pixel |
|---|---|---|---|
| `SHARP` | Sharp pixels | Each console pixel a solid block, all the same width at any scale ("sharp bilinear") | 1 |
| `SMOOTH` | Smooth | Bilinear | 1 |
| `SCANLINES` | Scanlines | Sharp pixels with a dark gap between lines | 1 |
| `CRT` | CRT | Beams that widen with brightness (bloom), softer across than down, an aperture grille | 3 |
| `LCD` | Handheld LCD | Sharp pixels with a thin dimmed grid between them | 1 |
| `COMPOSITE` | Composite | Brightness blurred a pixel either side and colour two, along each line only: dithering blends, colour bleeds | 5 |

`SHARP` is the default: a system without a choice uses it, and choosing it removes the choice.
Clients list the filters in this order with these labels. The in-game menu and the account's
own settings both change the filter for the game's system (never for a game alone), and the
change shows at once.

## The limit every filter has to fit

A client may be a Fire TV Stick drawing 1080p, so a filter that cannot be drawn cheaply there
is not a filter SovEmu has. Each one is:

- **One pass** over the screen: no screen-sized render target, no history of earlier frames
  (which rules out LCD ghosting and phosphor persistence). The only extra work allowed is the
  frame-sized conversion below, which is the same for every filter.
- **At most five reads** of the frame per screen pixel, using the GPU's bilinear filtering
  for blends. Multi-pass and edge-detecting scalers (xBR, HQx, ScaleFX, Lottes' full CRT,
  NTSC signal emulation) read far more and are left out for that reason.
- **One program per filter**, compiled when first chosen (`#define FILTER n`), so no pixel
  branches on which filter it is.
- **No per-frame work on the CPU**: the frame goes from the decoder to the shader as a texture.
- **One fetch per read.** A decoder that hands over separate Y, U and V planes (a software VP8
  decoder) would make every read three fetches: CRT nine per pixel, Composite fifteen, which
  dropped frames on the Android TV emulator. Such a frame is first converted to one RGB texture
  at its own size, three reads per frame pixel (a 640×448 frame is about 14% of a 1080p screen's
  pixels), and the filter reads that once per read. On the emulator this took CRT from 47 to
  59–60 fps and Composite from 39–43 to 50–51.

A grid effect (scanlines, the CRT, the LCD grid) fades out where a cell would be smaller than
two or three screen pixels, where it would only alias into moiré (a phone held upright, a
small browser window). Frames of twice the lines (480i, a 3D core at 2×) get scanlines per pair
of rows (`scanLines()`).

## The shader

[display-filters.glsl](display-filters.glsl) is the reference: GLSL ES 1.00, used as it is
by the web client (WebGL 1) and Android (OpenGL ES 2), and translated line for line into Metal
on iOS. A client supplies `frame(uv)` (the frame as RGB, whatever the decoder gave: a texture,
an external OES image, or Y, U and V planes), the `sourceSize` and `outputSize` uniforms and the
`uv` varying, and calls `filtered()`. `uv` is the frame's own space, (0,0) its top left: a
client whose texture is cropped or flipped (a hardware decoder's padded output) maps `uv` to
the texture inside `frame()`, never in the filter.

| Client | Where |
|---|---|
| Web | `src/lib/filter.ts` (WebGL canvas over the video element; Sharp and Smooth are the video element itself) |
| Android | `common/stream/.../FilterDrawer.kt` (WebRTC's `GlDrawer`, one shader for each decoder output and filter) |
| iOS | `Apps/Shared/MetalVideoView.swift` and `Apps/Shared/Shaders/Filters.metal` |

## The API

```graphql
displayFilters: [SystemDisplayFilter!]!                              # the user's choices
setDisplayFilter(system: ID!, filter: DisplayFilter!): SystemDisplayFilter!
```

Stored per user and system in `display_filters`. A client reads the list when a game starts and
when its settings screen opens, and treats a value it does not know (a filter added after it was
built) as `SHARP`.
