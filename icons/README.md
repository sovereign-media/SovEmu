# SovEmu's icons

Every client draws [Lucide](https://lucide.dev) (ISC licence), at the same version, so the same
place shows the same glyph on the web, Android and the Apple TV. The web client draws it through
`lucide-react`; the apps draw a copy that `generate.mjs` writes from `lucide-static`, pinned here
at the web's version.

| File | What |
|---|---|
| `icons.json` | `icons`: the icons the apps draw, by Lucide's names (`gamepad-2`); `filled`: those also drawn filled, as the web's `fill-current` (the Play buttons' play) |
| `own/` | The few SovEmu draws itself, in Lucide's style, where Lucide has none: `wifi-alert` and `wifi-up` (the stream's quality notices, the web's `QualityChip`) |
| `generate.mjs` | Writes each app's copy |

## Every app's copy

| Client | Files |
|---|---|
| Android | `common/designsystem/.../ui/Lucide.kt`: `object Lucide`, an `ImageVector` per icon (`Lucide.Gamepad2`, `Lucide.PlayFilled`), drawn with `LucideIcon(icon, size = 20.dp)` |
| iOS | `Apps/Shared/Lucide.xcassets`: an image set per icon (`lucide-gamepad-2`), Lucide's SVG kept as a vector and drawn as a template; `Apps/Shared/Lucide.swift`: `enum Lucide` naming them, drawn with `LucideIcon(.gamepad2, size: 20 * dp)` (Theme.swift) |

Never use an SF Symbol or a Material icon in an app: add the Lucide icon the web draws in that
place to `icons.json`, and run the generator.

```bash
cd icons
npm ci
node generate.mjs                 # clients are this repository's submodules
node generate.mjs --clients <dir> # or checkouts of them in <dir>
```

It refuses to run when `SovEmu.Web` draws another Lucide version: pin that one in `package.json`
first. Every output is generated: change `icons.json`, `own/` or the version, never an output.
