# SovEmu's logo

The mark is Sovereign's shield with an 8-bit S in place of Sovereign's S: SovEmu as Sovereign's
retro-games sibling. The icon is the mark in white on SovEmu's blue, `#4169E1` (the web client's
accent). The wordmark is "Sov" and "Emu" in Inter Bold, "Emu" in the blue. The apps' own icons
and TV banners (Android's and Apple's alike) put the mark on the apps' look instead: their dark
surface with the server's Screens background over it. The docs take the apps' look too.

| File | What |
|---|---|
| `sovemu-mark.svg` | The mark alone, white, 282×366 |
| `sovemu-icon.svg` | The icon on a rounded 512 tile, for favicons and anywhere a rounded tile is wanted |
| `sovemu-icon-square.svg` | The icon full bleed, for platforms that round the corners themselves |
| `sovemu-wordmark.svg` | The name, outlined, for dark backgrounds |
| `png/` | The icon as PNG: full-bleed squares at 1024, 512, 192, 180 and 114 (store listings, opaque), and the rounded tile at 512 and 192 |
| `store/amazon/` | The Amazon Appstore listing, uploaded by hand: the icons (114 and 512, the apps' icon), the Fire TV icon (1280×720, the mark and name inside Amazon's 882×448 safe area), the Fire TV background (1920×1080, no logo, lit on the right), the promotional image (1024×500), and screenshots (1920×1080, opaque) made from the docs' Android TV pictures, whose games are all SovEmu.Proofs' fictional library |
| `sovereign-shield.svg` | Sovereign's shield outline, copied from `Sovereign.Design/brand/sovereign-logo.svg` |
| `fonts/` | Inter Bold and its licence (SIL OFL), copied from Sovereign.Design |

## Every size, in every client

`generate.mjs` draws the mark once and writes everything above, plus each client's copies:

| Client | Files |
|---|---|
| Web | `SovEmu.Web/public/favicon.svg`, `apple-touch-icon.png`, `sovemu-mark.svg` (the brand next to the name) |
| Docs | `SovEmu.Docs/public/favicon.svg`, the mark alone, blue on a light browser and white on a dark one, with `favicon-light.svg` and `favicon-dark.svg`; the apps' icon as `apple-touch-icon.png` (the mark on their backdrop, as Android's launcher icon); `sovemu-mark.svg` (the brand mark, next to the name in the header); and `link-preview.png`, the 1200×630 picture a link to the site shows in a chat or a social post (the mark, the name and what SovEmu is, on the apps' backdrop) |
| Android | the launcher icon's foreground and themed layer (`common/feature/.../drawable/ic_launcher_foreground.xml`) and its background (`ic_launcher_background.xml`: the apps' dark surface and the Screens background, as the iPhone's icon), the Android TV and Fire TV banner (`banner.xml`, laid out as the Apple TV's Top Shelf), and the design system's mark (`common/designsystem/.../drawable/sovemu_mark.xml`) |
| iOS | `Apps/Mobile/Assets.xcassets`: `AppIcon` (one opaque 1024 image) and `SovEmuMark` (a template image) |

Never edit an output: change `generate.mjs` or a source here, then run it.

```bash
cd brand
npm ci
node generate.mjs                    # the clients are this repository's submodules
node generate.mjs --clients <dir>    # or checkouts of them in <dir>
```

Then commit each client's changes in its own repository, with a PR there, as for any change that
spans the repositories.
