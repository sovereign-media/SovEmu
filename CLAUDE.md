# SovEmu

A self-hosted console emulation server: a Rust backend runs libretro cores (through C bindings)
and streams them to web, Android and iOS clients over WebRTC. Personal/family scale, a single
Linux box (a GPU is optional: 3D systems render on it when present, else in software), SQLite
for storage. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) is the design and the decisions behind
it; [docs/ROADMAP.md](docs/ROADMAP.md) the phases; open items there link their own issues.

The repository follows the layout of `sovereign-media/sovereign`: the backend lives in-tree under
`SovEmu.Backend/`, and each client is a project at the root. The clients are their own
repositories, checked out as **unpinned submodules** (`branch = main`, `ignore = all`; update with
`git submodule update --remote`): `SovEmu.Web` (Vite + React + TanStack Router, Tailwind),
`SovEmu.Android` (Kotlin + Compose, phones and Android TV) and `SovEmu.iOS` (SwiftUI + XcodeGen,
Apple TV; its iPhone and iPad app is paused, kept in the tree but not built or tested), and the documentation site, `SovEmu.Docs` (Starlight, built and written the way
Sovereign's documentation is), and `SovEmu.Proofs` (private: the fictional game library every
screenshot is taken from, with the demo server it runs on, the proof core that plays it, and the
captures; screenshots never show a real library). Each has its own README, `.claude/rules/`, CI and PRs. A change here
that changes what the docs say (a setting, a default, a screen) gets a PR in `SovEmu.Docs` too.
**The image never builds the web client**: it takes a release of it, as Sovereign takes
Sovereign.React's (#308). `scripts/fetch-web.sh` downloads one into `.web/`: `bleeding` (the web
repository's main) for every bleeding build, the release `versions.json` pins (with its SHA-256)
otherwise. A web release never starts a build here; a manual CI run on `main` does.

## Rules that apply everywhere

The detail for each part loads from `.claude/rules/` when you work on its files (see below).

- **One libretro core per process, and the server never runs one.** The server starts one
  `sovemu-worker` per game session; cores and codecs are linked only into the worker.
- **Never lose a player's progress**: saves are written atomically, and a worker is always asked
  to shut down before it is stopped.
- **Never commit secrets, cores, ROMs or BIOS files.** Secrets come from the environment or
  BuildKit secrets; the ROM library is mounted read-only and never written.
- **The API is GraphQL, and only GraphQL**; files it hands out are signed URLs. A schema change,
  the gameplay contract ([docs/GAMEPLAY.md](docs/GAMEPLAY.md)), the controller definitions ([docs/CONTROLLERS.md](docs/CONTROLLERS.md))
  and the display filters ([docs/DISPLAY_FILTERS.md](docs/DISPLAY_FILTERS.md)) are shared by
  every client: change the server and all three clients together.
- **Every setting is an environment variable** (`SovEmu__<Area>__<Name>`); UI buttons are
  shortcuts, never the only way.
- **One image** (`SovEmu.Backend/Dockerfile`), Debian x86_64, the same for every host.
- **The logo comes from `brand/`.** `brand/generate.mjs` writes every client's icons, favicons,
  banner and brand mark from one drawing; change it and run it, never edit an output.
- **The icons are Lucide, at the web's version, everywhere.** The web imports `lucide-react`;
  `icons/generate.mjs` writes the apps' copies (Android's `Lucide.kt`, iOS's `Lucide.xcassets`)
  from the list in `icons/icons.json`. Never an SF Symbol or a Material icon.
- **Long text goes through a file.** Commit messages and PR or issue bodies are written with the
  Write tool to `test-results/<task>.md` (named for the task) and passed with `-F` /
  `--body-file`, never a heredoc.
- **Trunk-based on `main`**: see [git-branching.md](.claude/rules/git-branching.md).

| Rule file | Loads for |
|---|---|
| `rust.md` | all of `SovEmu.Backend/`: crates, visibility, errors, unsafe, logging, tests |
| `backend-worker.md` | LibretroFfi, RetroHost, TestCore, Media, Worker: cores, GPU, saves, encoding |
| `backend-server.md` | Server, Sessions, Identity, Assets: GraphQL, sign-in, database, jobs, telemetry |
| `backend-library.md` | Library and the cores list: systems, providers, core releases |
| `settings.md` | `Config`, `.env.example`, compose: how a setting is added |
| `container.md` | Dockerfile, bake, compose, CI, hooks, scripts |
| `contracts.md` | schema, wire format, controllers, in every client |
| `test-roms.md` | the free ROMs, capture clips, the encoder bench and `docs/research/`: Artemio's 240p Test Suite first |

## Projects

All Rust crates live under `SovEmu.Backend/`, one Cargo workspace. The server is a stack of
**areas** (Settings, Catalog, Play, Ops), each owning its tables, logic and errors, under a
GraphQL layer (Api) and a binary that wires them (Server); `SovEmu.Server/tests/architecture.rs`
checks the graph below, that areas have no web framework, and that every query names only its
own crate's tables (`sovemu_db::OWNERS`).

| Project | Crate | Purpose |
|---|---|---|
| `SovEmu.LibretroFfi` | `sovemu-libretro-ffi` | bindgen over `include/libretro.h` (types and constants) plus the C shim for libretro's variadic log callback. |
| `SovEmu.RetroHost` | `sovemu-retro-host` | The safe frontend: loads a core, answers the environment callback, runs a frame at a time; states, cheats, options, headless EGL. |
| `SovEmu.TestCore` | `sovemu-test-core` | A deterministic libretro core that tests load like a real one. Never shipped. |
| `SovEmu.Media` | `sovemu-media` | Encoding: colour conversion, VP9 (libvpx), Opus. Knows nothing about libretro. |
| `SovEmu.Protocol` | `sovemu-protocol` | The gameplay contract (`docs/GAMEPLAY.md`): the `input` and `control` DataChannels' messages, signalling JSON, and `vectors.json`. Nothing internal. |
| `SovEmu.Ipc` | `sovemu-ipc` | What the server and its workers agree on: the JSON-line IPC, and the addresses a session advertises (`net.rs`). |
| `SovEmu.Relay` | `sovemu-relay` | The built-in TURN relay (over `turn-server-proto`): per-player minted credentials, relaying only to the server's own sessions. |
| `SovEmu.PortMapping` | `sovemu-port-mapping` | Asks the home router to forward the session and relay ports (UPnP IGD and NAT-PMP, both written here), renews and removes the mappings. |
| `SovEmu.Assets` | `sovemu-assets` | Signed file URLs and the server's generated secrets. |
| `SovEmu.Identity` | `sovemu-identity` | Accounts and sign-in: oauth-as with OpenID Connect over it. |
| `SovEmu.Library` | `sovemu-library` | The ROM library without the database: systems, scanning, labels, BIOS, metadata providers, cores. |
| `SovEmu.Worker` | `sovemu-worker` | The per-session binary (`session`, `serve`, `headless`, `probe`, `gpu`, `encoders`, `connection-test`). |
| `SovEmu.Sessions` | `sovemu-sessions` | Starts and drives workers; GPU and encoder reports; the connection test. Never links a core or a codec. |
| `SovEmu.Controllers` | `sovemu-controllers` | docs/CONTROLLERS.md as code: inputs, RetroPad buttons, bindings and their checks, each system's controls. No storage. |
| `SovEmu.Config` | `sovemu-config` | Every setting (`Config`, read once from the environment), the structured ones, where each value came from, the data folder's layout. |
| `SovEmu.Db` | `sovemu-db` | The SQLite database: opened and migrated (`migrations/`), write transactions, and which crate owns each table (`OWNERS`). |
| `SovEmu.Jobs` | `sovemu-jobs` | The job runner: one run of a job at a time, lanes, `job_runs`, cancellation. Knows nothing of what a job does. |
| `SovEmu.Settings` | `sovemu-settings` | Area: emulator settings per system, the installed cores, backgrounds, system photos, menu music. |
| `SovEmu.Catalog` | `sovemu-catalog` | Area: games and systems as players see them, scanning, game information and artwork, search, patches, favourites, collections, Home, the library's jobs. |
| `SovEmu.Play` | `sovemu-play` | Area: starting and driving sessions, saves, cheats, controller mappings, display filters, codecs, failures, statistics, the relay. |
| `SovEmu.Ops` | `sovemu-ops` | Area: the jobs' schedule, backups, storage, resources, activity, client events, logs, telemetry, the About pages. |
| `SovEmu.Api` | `sovemu-api` | GraphQL over the areas: resolvers check access and call an area, errors become `extensions.code`. No SQL. |
| `SovEmu.Server` | `sovemu-server` | The process the container runs: startup (builds each area), the router, `/media` files, the web client's files. |
| `SovEmu.Web` | (npm `sovemu-web`) | The web client: a static Vite SPA the server serves. A submodule; the image takes its release. |

```
LibretroFfi  (root — no workspace references)        Media     (no workspace references)
    ├── TestCore   (types only; default features off) Protocol  (no workspace references)
    └── RetroHost                                     Ipc ──► Protocol
            └── Worker ──► Media, Protocol, Ipc
Library   (no workspace references)                  Assets    (no workspace references)
Sessions ──► Library, Protocol, Ipc   (starts workers; never links a core or a codec)
Identity  (no workspace references)                  Relay     (no workspace references)
PortMapping (no workspace references)                Db, Jobs  (no workspace references)
Controllers ──► Library
Config ──► Controllers, Identity, Ipc, Library, Sessions
Settings ──► Config, Db, Identity, Ipc, Library, Sessions                  ┐ areas: each owns
Catalog  ──► Settings, Jobs, Config, Db, Identity, Library, Sessions       │ its tables, has its
Play     ──► Catalog, Settings, Assets, Controllers, Relay, PortMapping, … │ own error, and no
Ops      ──► Play, Catalog, Settings, Jobs, …                              ┘ web framework
Api    ──► the areas, Identity, …   (GraphQL; no SQL)
Server ──► Api, the areas, Jobs, Identity, Assets, …   (startup, router, /media; never links a core or a codec)
```

## Build and test

```bash
cd SovEmu.Backend
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace     # once: cargo install cargo-nextest --locked
../scripts/coverage.sh            # line coverage → ../coverage/
```

The pre-push hook (`.githooks/pre-push`; once per clone, `git config core.hooksPath .githooks`)
runs these for whatever a push changes. A Claude Code session turns it on itself
(`scripts/session-start.sh`, the SessionStart hook), and in a cloud session installs what it needs:
never push with `--no-verify` to get past it, since a failure it would have caught costs a
20-minute container build in CI.

## Running locally (macOS)

Needs `brew install libvpx opus pkgconf` (and Node 22.23.4+ to work on the web client). From
the repository root:

```bash
scripts/fetch-cores.sh fceumm                         # → cores/fceumm_libretro.dylib
scripts/fetch-free-roms.sh                            # → sovemu-data/roms/{nes,snes,gb,gbc,gba,…}
scripts/fetch-web.sh bleeding                         # → .web (the web client; no argument: the pin)
cd SovEmu.Backend && cargo build --release -p sovemu-worker -p sovemu-server
target/release/sovemu-server --data-dir ../sovemu-data --cores-dir ../cores \
  --web-dir ../.web --http 127.0.0.1:8080
# open http://127.0.0.1:8080: first visit creates the admin account
```

`npm run dev` in `SovEmu.Web` (`git submodule update --init --remote SovEmu.Web`) proxies the API
to that server; `--web-dir ../SovEmu.Web/dist` serves a build of it instead. `sovemu-worker headless` runs a game
with no server (`--core`, `--rom`, `--frames`, `--hold 200-205:start`, `--out`).
