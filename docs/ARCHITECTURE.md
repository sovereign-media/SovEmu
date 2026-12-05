# SovEmu architecture

The v1 design and the decisions behind it, agreed in sovereign-media/SovEmu#1 (2026-11-13). The phases are in [ROADMAP.md](ROADMAP.md).

## Decisions

| Area | Decision |
|---|---|
| Systems | 2D cores (NES, SNES, GB/GBC/GBA, Virtual Boy, Mega Drive, Master System, Game Gear, SG-1000, Mega-CD, 32X, PC Engine and its CD, Atari 2600/7800/Lynx, Neo Geo Pocket, WonderSwan, Intellivision, ColecoVision, Vectrex, PS1, arcade, Neo Geo; a system is shown only once it has games) and, since the user asked for them, 3D cores that render with OpenGL: N64 (Mupen64Plus-Next), Dreamcast (Flycast), GameCube (Dolphin) and PS2 (PCSX2). |
| Server | Linux. A GPU is optional: the worker renders 3D cores through headless EGL on whichever GPU passes a startup probe (AMD/Intel via Mesa), else on Mesa's software renderer, llvmpipe (playable for lighter games, slow for GameCube and PS2). Video encoding stays on the CPU. |
| Scale | Personal/family, single node |
| Database | SQLite (WAL mode) via `sqlx` with migrations; large files stay on disk |
| Licensing | Non-commercial, so non-commercial cores (snes9x, genesis_plus_gx, etc.) are allowed |
| ROMs / BIOS | Shared library managed by the admin: the server scans a `roms/` folder; BIOS files are in `SovEmu__Paths__Bios` in any layout (a folder per system recommended), found by MD5 or by name and linked per session where each core reads them. No user uploads. |
| Multiplayer | Single-player first. The data model allows multiple players and spectators later. |
| Mobile clients | Native Kotlin (Android) and Swift (iOS), both using libwebrtc |
| Auth | Local accounts (argon2) with a role (`viewer` or `admin`). Sign-in is `SovEmu.Identity`: an OAuth 2.1 authorization server from the `oauth-as` crate, stored in SQLite, with OpenID Connect over it. The web client signs in with the code flow and PKCE; the apps with the device grant, or a password fallback; the API takes bearer access tokens |
| Video | VP9 (libvpx real time, on the CPU), the only codec (#348): encoded at the console's native resolution, the 2D systems in 4:4:4 (profile 1, unscaled) to a client that takes it and in 4:2:0 doubled to one that does not, the 3D systems in 4:2:0 with camera tuning. On SovEmu's clips it needs about half VP8's bits for a 3D picture, and its 4:4:4 beats doubled VP8 on 2D (#342). The Android app decodes it itself, on four threads (WebRTC's own decoder used one). VP8 and H.264 (#336) were removed; the per-client codec choice (`codec.rs`) stays for the codecs to come |
| Audio | Opus at 48 kHz, resampled from the core's own rate with `rubato`, each emulated frame's sound sent at once as one packet of 5 ms Opus frames (none of it waits for the next frame), sent as redundant audio (RED, RFC 2198) to clients that offer it, so a lost packet is rebuilt without a retransmission |
| Input | Unreliable, unordered WebRTC DataChannel; each packet carries a sequence number and the full button state |
| Designed for, not in v1 | Rewind/fast-forward, cheats, RetroAchievements (rcheevos), per-game controller remapping |

## Architecture

**Constraint:** libretro cores keep their state in global variables, and their callbacks are bare C function pointers with no user-data pointer. Two instances of the same core can't share a process, and a crashing core takes its process down with it. So SovEmu runs **one worker process per game session**, managed by a supervisor server.

```
 Web / Android / iOS client
        │  HTTPS: GraphQL (sign-in, library, sessions, the SDP offer and answer)
        ▼
 ┌──────────────────────── sovemu-server (axum/tokio) ────────────────────────┐
 │ GraphQL API · auth · ROM library · SQLite · session orchestrator · signal │
 └──────────────┬─────────────────────────────────────────────────────────────┘
                │ spawn + IPC (JSON lines on the worker's stdin/stdout)
                ▼
 ┌──────── sovemu-worker (1 per session) ────────┐
 │ libretro core (dlopen via libloading)         │
 │ frame loop → pixel convert → VP9 ─────────────┼──► WebRTC video track
 │            → resample → Opus ─────────────────┼──► WebRTC audio track
 │ input_state ◄── DataChannel (unreliable) ◄────┼─── gamepad / touch input
 │ SRAM / savestates ──► disk                    │
 └───────────────────────────────────────────────┘
```

- The worker owns the WebRTC peer ([`str0m`](https://github.com/algesten/str0m), sans-IO). The server only relays the client's SDP offer and the worker's answer, in one `sessionOffer` mutation: signalling is non-trickle, so every candidate is in them and none follows. It never handles media.
- Frames are encoded at native resolution (e.g. 256×224). Clients scale up through the display filter the player chose for the system, one shader pass on the client's GPU ([DISPLAY_FILTERS.md](DISPLAY_FILTERS.md)).
- The run loop must not assume one emulated frame per tick, so that fast-forward (run N frames, encode the last) and rewind (ring buffer of compressed state deltas) can be added later.
- NAT traversal: each worker asks STUN servers (Cloudflare's and Google's free ones) for its socket's public address and offers it as a server-reflexive candidate beside its host one. It runs full ICE, not ICE-lite, so it sends its own connectivity checks: with the client's, they open both routers (hole punching), so most players away from home connect with nothing forwarded. Clients get the same STUN servers. For the rest (symmetric or carrier-grade NAT, blocked UDP) a TURN relay is built into the server (`SovEmu.Relay`, always on, on port 3478), the only TURN server SovEmu uses. Neither has a setting, so there is nothing to misconfigure. It mints each signed-in player's short-lived credentials itself and relays only to the server's own game sessions, over loopback.
- IPv6: where the host has a global IPv6 address, each worker also binds an IPv6 socket on its session port, to that one address, and offers it as a second host candidate. A player with IPv6 then connects to it directly: there is no NAT on the way, so no STUN and no port forwarding (a router's IPv6 firewall opens for it the same way, from the worker's own checks). str0m answers a check only when its destination is one of its candidates, and the IPv4 socket binds every address, so its datagrams are tagged with the one advertised IPv4 address; the IPv6 socket's are tagged with its own. Replies leave by the socket of their destination's family. The stream's thread waits on both sockets at once with `ppoll` (`SovEmu.Worker/src/udp.rs`), whose timeout is a high-resolution timer: a socket's own read timeout is rounded up to the kernel's tick and woke every frame milliseconds late. The address is found the way the IPv4 one is (the OS's route to a documentation address), only beside a wildcard IPv4 bind, and `SovEmu__Streaming__AdvertiseAddressV6` sets it or turns it off. A container on a bridge network usually has no global IPv6 address, so it offers IPv4 alone. STUN and the relay stay IPv4 only.
- Port forwarding without router setup (`SovEmu.PortMapping`, in the server, never a worker): at startup the server asks the home router to forward the session ports (UDP) and the relay's port (UDP and TCP) to its LAN address. It tries NAT-PMP (RFC 6886, asked of the default gateway) and UPnP IGD (an SSDP search, then SOAP) at once and prefers NAT-PMP when both answer; both are written in the crate over reqwest and roxmltree, which the server already links (`igd-next` would add HTTP/2 and two XML crates; `crab_nat` fixes NAT-PMP's port, so it can't be tested against a fake on loopback). Every URL a UPnP router hands out must be at the address that answered the search. Mappings are asked for two hours and renewed at half the lifetime the router grants (a router that only keeps permanent ones is refreshed every 30 minutes); when the router stops answering it is searched for again, and with none found, again every ten minutes. A session port may come back as another external port; the relay's must be the same, since players are told 3478. The server hands each worker its port's public address (`--public`), which the worker offers as a second server-reflexive candidate when STUN saw another (a symmetric NAT, or a port the router chose). A router whose own address is private (double NAT, carrier-grade NAT) is logged and its address never offered. On shutdown the mappings are removed, within five seconds. One setting, `SovEmu__Network__PortMapping` (on), since it changes another device.

### Repository layout

The repository mirrors `sovereign-media/sovereign`. The backend is in-tree under
`SovEmu.Backend/`, one directory per crate. Each client is a separate project at the root. The
native clients will be separate repositories checked out as unpinned submodules, so the
server/client boundary is also a git boundary. `SovEmu.Web`, the first client, has its own
repository too, [sovereign-media/SovEmu.Web](https://github.com/sovereign-media/SovEmu.Web),
checked out as a submodule like the others and released as Sovereign.React is: a merge to its
`main` refreshes a rolling `bleeding` bundle, and `vX.Y.Z-rc.N` and `vX.Y.Z` tags cut versioned
ones. The image never builds it (#308): `scripts/fetch-web.sh` downloads a release into `.web/`
before the build, `bleeding` for every bleeding image and the release `versions.json` pins, with
its SHA-256, otherwise. A web release does not start a server build; a manual run of CI does.

```
SovEmu/
  SovEmu.Backend/            Cargo workspace (built and tested from here)
    SovEmu.LibretroFfi/      bindgen over include/libretro.h + variadic log shim     [Phase 0]
    SovEmu.RetroHost/        safe frontend: load core, environment, run loop         [Phase 0]
    SovEmu.TestCore/         deterministic cdylib core for tests                     [Phase 0]
    SovEmu.Worker/           per-session binary (headless now, WebRTC later)         [Phase 0]
    SovEmu.Media/            pixels→I420/I444, VP9 (libvpx), Opus, resampling        [Phase 1]
    SovEmu.Protocol/         the gameplay contract: DataChannel messages, signalling [Phase 1]
    SovEmu.Ipc/              server ↔ worker messages, advertised addresses
    SovEmu.Server/           axum: web client + API, auth, SQLite, orchestration     [Phase 2]
  SovEmu.Web/                submodule: Vite + React + TanStack Router (Radix UI), static; the image
                             takes its release (versions.json, scripts/fetch-web.sh)
  SovEmu.Android/            submodule: Kotlin + Compose, Stream libwebrtc, gamepad + touch
  SovEmu.iOS/                submodule: SwiftUI + XcodeGen, LiveKit WebRTC; Apple TV (iPhone paused)
  docs/  scripts/  .claude/  .github/
  cores/  roms/  system/     gitignored: fetched cores, admin ROM library, BIOS
```

Dependencies point one way. `Worker` uses `RetroHost` (which uses `LibretroFfi`), `Media` and
`Protocol`. `Media` knows nothing about libretro: it takes RGBA frames and interleaved samples.
`Protocol` is shared by `Worker` and `Server`. `Server` never links a core: it starts
`sovemu-worker` processes and talks to them over IPC.

### The API: GraphQL

The API is GraphQL (async-graphql), chosen to match Sovereign's and so that the web, Android and
iOS clients share one typed contract: `SovEmu.Server/schema.graphql`, checked in and kept current
by a test, from which the web client's TypeScript is generated. There is no REST API. Plain HTTP
remains only where GraphQL does not fit: files (`/media/…`, artwork and save screenshots, whose
URLs the API returns), and `/health` for probes. File URLs are signed as Sovereign signs its own:
an HMAC-SHA256 over the user, the path and an hour-rounded expiry, in `Sov-UserId`, `Sov-Expiry`
and `Sov-Signature`. Any client loads them without a cookie, a leaked one is good for one user's
files for a day, and they stay cacheable within the hour. Long operations
(starting a game, metadata lookups, mirror syncs) are followed by polling a query, not by
subscriptions.

### Server, sessions and the library

`sovemu-server` is the container's main process. It serves the web client and the GraphQL API
(`/graphql`; files the API points to under `/media/`), owns
the SQLite database, scans the library, and runs game sessions. Each session is a
`sovemu-worker session` child process. The server sends it JSON-line requests on stdin
(`offer`, `save_state`, `load_state`, `reset`, `set_disc`, `set_cheats`, `shutdown`, each with
an id) and reads replies and events from its stdout: replies `answer`, `done` and `error`; while
it loads, `progress`, `options`, then `ready` or `failed`; while it plays, `client_connected`,
`client_disconnected`, `pipeline`, `health` and `client_stats`; and `exiting` as it leaves
(`SovEmu.Ipc`). The worker exits when stdin closes, so a crashed server never leaves
orphans. It also exits on `shutdown` or after the idle timeout. A user has at most one session.
Each session gets one UDP port from a fixed range, so the container publishes that range.

Library folders follow the Recalbox/Batocera names (`nes/`, `snes/`, `megadrive/` …), plus
aliases (`genesis/`, No-Intro style names). A file outside a known folder is placed by its
extension, but only when exactly one system claims that extension. A rescan updates rows in place
by path, so game ids (and with them play history and saves) survive a rescan.

### Library modes

`SovEmu__Library__Mode` sets how the server uses the library:
- **`direct`** (the default): read games from where they are. This is right for local
  disk or a NAS on the LAN.
- **`cache`**: for a remote share; see below.
- **`mirror`**: copy the library's games (optionally only some systems; never the artwork
  folders beside them) into `/sov-data/library` and play from there. A background sync copies new and changed files (size, and modification time
  within 2 s), removes deleted ones, and then rescans. The NAS stays mounted read-only as its
  source.

### Game information

`SovEmu.Library`'s `info/` holds one client per source (FBNeo DATs, ScreenScraper), each a
`Provider`, and everything specific to a source stays behind it: how it is asked, its
credentials, its account's limits, how it fails, and how its media are fetched
(`fetch_media`). The server builds the sources `SovEmu__Metadata__Sources` names through
`info::build` and names none of them, so a source can be replaced by changing only the library.
FBNeo's DATs name arcade and Neo Geo sets; ScreenScraper matches every other file by MD5, size
and name (hashes find hacks, translations and homebrew a name search misses). Both answer in XML,
read with `quick-xml` into typed structs. LaunchBox's dump
and TheGamesDB were sources once and were removed.

Every request a source makes, lookups and downloads alike, goes through its own gate
(`info/resilience.rs`): at most its account's threads at once (a semaphore), their starts spaced
by its per-minute limit (`governor`), a download holding its slot until its body is read;
transient failures (no answer, a timeout, a 5xx, a busy or thread-limit answer) retried after a
growing, jittered wait or the server's `Retry-After` (`backon`); and a circuit breaker that pauses the source after five requests
in a row fail even after their retries, for a cooldown that doubles each time, then lets one
request test it. A used-up quota pauses it until midnight UTC; refused developer credentials stop
it until the server restarts. What waits for a paused source is not counted as failed.

Game information comes in two steps, each asked for on its own, for one system or all (the Game
information admin page, or after each scan): **lookups** (`metadata/mod.rs`) ask the sources
about games, for their information, where their media are, or both, and **downloads**
(`metadata/artwork.rs`, the `downloads` job) fetch those media, by the source that gave each
link, spending no lookup. A lookup asks a source only while it could add something asked for.
Information goes into `game_metadata`; each source's answer (found, not found, or failed and
why) into `game_lookups`, so failed lookups are counted per system and asked again; and each kind
of media (box art, a screenshot, the logo, the video) into `game_media`: not asked, `none` (the
source has none), `queued`, `downloaded` or `gave_up`, with its link as the source's opaque
handle (ScreenScraper's URL without credentials, which are added again only to fetch it). Earlier
sources' fields win and later ones fill the gaps; each information field remembers its source
(`field_sources`), and each source's id for the game is kept (`provider_ids`), so a later lookup
asks for that game rather than matching the file again. A lookup replaces information only when
asked for it (or the game had none) and never clears what a source no longer knows. Asked for a
kind of media again, it queues that download afresh even when the link is the same. A download
that fails counts an attempt and is not tried again in the same run; after three it gives up, and is
tried once more each day after that (so a small daily quota fills a collection in over time) or
when an admin asks. Pictures are asked for at the size they are shown
(`SovEmu__Artwork__MaxPixels`) and kept as lossy WebP; videos only with
`SovEmu__Metadata__Videos`. The files live in `/sov-data/artwork/games/<game id>/` (`box.webp`, `shot.webp`, `marquee.webp`,
`video.mp4`), pictures as lossy WebP, and are a game's only
artwork: the scan reads ROMs alone, never the artwork folders a Batocera library keeps beside them
(`images/`, `videos/`). The API's artwork
kinds map onto them: `thumb` is the box art, `image` the screenshot, `marquee` the logo. After
every scan a reconcile job (`metadata/reconcile.rs`) deletes what games no longer in the library
left (their information, downloaded files and resized copies) and forgets downloaded files that
went missing, so the download job fetches them again. The game API returns the looked-up title, with the file's own title in
`file_title`, plus description, release date, developer, publisher, genre, players and rating.

### A remote library

The library can sit on a share reached over a tunnel. That means about 100 ms per request and a
few MB/s. Three things keep the slowness away from playing:
- **Cartridge games:** a game is read into memory when it loads, so play itself never touches the
  network.
- **Disc games:** a disc is read during play on the core's own CD thread (Beetle PSX's
  `async` access method).
- **The cache:** `/sov-data/cache/games` holds what has been played:
  - a game is served from its copy once it has been played;
  - small files are copied straight away; disc images are copied after their first session;
  - least recently used files go first;
  - files that refer to other files (`.cue`, `.m3u`) stay on the share.

A copy counts as current when its size matches the original's and its modification time is within
2 s. Filesystems store these times at different precisions.

### What a worker may use

A core that leaks or spins must end its own session, never the server or another player's
(#282). Every worker gets its limits as arguments (`SovEmu.Sessions/src/limits.rs`, per system:
`SovEmu__Systems__<id>__Limits__*` over `SovEmu__Sessions__Limits__*` over SovEmu's defaults)
and applies them to itself before it loads the core (`SovEmu.Worker/src/limits.rs`), so nothing
the core runs is ever without them:

- **Memory** is what the worker holds, resident and swapped out, watched by the worker four
  times a second. Over the limit, the
  stream loop ends the session as a quit does, so the battery save and the auto state are
  written, and the server records it as `over_limit`. A worker that cannot leave (stuck
  allocating inside a frame) aborts at 125% of the limit, or 10 s after going over, telling the
  server first; the battery save is then at most 10 s old and the auto state the previous
  session's. Address-space limits (`RLIMIT_AS`, `RLIMIT_DATA`) are not used: every session
  reserves several times what it uses (a 2D game 1 GiB of address space for 110 MiB resident).
- **Open files**: `RLIMIT_NOFILE`, soft and hard. **Core dumps** are off.
- **The kernel kills a worker first**: `oom_score_adj` 1000, so when the machine runs out of
  memory the server survives.
- **CPU and threads only through a cgroup.** `RLIMIT_NPROC` counts every process of the user,
  the server's too, and `RLIMIT_CPU` caps CPU seconds, which a long evening's session uses
  legitimately. Where the server's cgroup (v2) is delegated to its user (a systemd unit with
  `Delegate=yes`, rootless Podman), it moves itself into `sovemu-server/` and gives each worker
  `sovemu-workers/<session>/` with `memory.max` (at the hard limit, no swap, `memory.oom.group`),
  `pids.max` and `cpu.max`; the kernel's kill shows as `over_limit` too. A stock Docker or
  Kubernetes container mounts the cgroup tree read-only, or writable only by root (Docker's
  `--security-opt writable-cgroups=true`), so there it has none, and says so at startup.
- **Its own files, and nothing else** (`SovEmu.Worker/src/sandbox.rs`,
  `SovEmu__Sessions__Sandbox`). A core is C parsing a file a player chose, and the worker runs
  as the server's user, so before anything of the core's runs, while it is still one thread,
  the worker shuts itself in with Landlock: it may read the system, its core's folder, its game's
  folder, the library (and the server's mirror, cache and disc playlists) and the BIOS folder,
  and write only its player's save and state folders for the game, its system folder, its own
  temp folder (`TMPDIR`, one per session, removed when the worker exits), `/dev` and Mesa's
  shader cache. Never `server.json`, the database or another
  player's saves. No TCP either (the stream is UDP), and no signals to processes outside it. The
  server marks itself not dumpable, so its `/proc/<pid>/` entries (its environment, which holds
  its secrets, and its open files), which Landlock leaves readable, belong to root. Landlock
  needs no privileges, but needs Linux 5.13 or later with it enabled; without it sessions run as
  before, and the server says at startup which it is (`sovemu-worker sandbox`).

The defaults are several times what each system's sessions were measured to use, with rewind,
run-ahead and the encoder running ([docs/research/worker-limits-2026-11.md](research/worker-limits-2026-11.md)):
1 GiB, 2 CPUs and 64 threads for the 2D systems and the PlayStation; for the 3D ones 2 GiB (N64,
Dreamcast) or 4 GiB (GameCube, PS2), no CPU limit (they render on the CPU without a GPU) and 256
threads; 1,024 open files for all.

### Saves

Saves belong to a user and live under `/sov-data/saves/<user id>/<system>/`.
- **Battery saves** are `<game>.srm`. The worker restores one into the core's
  `RETRO_MEMORY_SAVE_RAM` at load, writes it back whenever it changes (checked every 10 s), and
  writes it again on exit. The names and format match RetroArch's.
- **Save states** are in `states/<game>/slotN.state`, each with a `slotN.png` screenshot of the
  last frame. Slot 0 is the auto state, written whenever a session ends, so the player can
  continue later.

Every write goes to a temporary file, flushed to the disk (`fsync`), and is renamed into place, the
rename flushed too, so a power cut leaves the old save or the new one, never an empty file. Writes
happen on a thread of the worker's own, in the order asked, since one flush can take a quarter of a
second on a slow disk: the stream's thread only copies what it takes from the core. A save state is
answered once it is on the disk, and the session ends only once every write is. The server never reads or writes
state data itself: it relays `save_state`/`load_state` to the session's worker, and only lists
and deletes the files.

### Web client and signalling

`SovEmu.Web` is a single-page app built with Vite to static files (no server runtime): one
`index.html`, whose screens TanStack Router picks from the URL without reloading the page. It
was Astro, one page per screen, until every page had become one React island; a page load per
screen then cost a fresh start of scripts, sign-in token and controllers for nothing. The screens
are built from Radix UI primitives (dialogs, selects, menus, progress, toasts) and Lucide icons;
the logic they drive (wire format, input, WebRTC, menu
stack, loading bar, home navigation) stays framework-free in `src/lib/`. The same Rust
process that serves `/graphql` serves those files (`index.html` for any page path), so the page
and the API share one origin. That
process is `sovemu-server`; `sovemu-worker serve` does the same standalone for development.

How a client plays a game, from starting it to the messages on its two DataChannels, is the
gameplay contract, [GAMEPLAY.md](GAMEPLAY.md); this section is why it is built so.

Signalling is a single request. The browser gathers all its ICE candidates, then sends the
complete offer's SDP with the `sessionOffer` mutation, which the server relays to that session's
worker and which returns the answer. The answer carries the server's
candidates: its IPv4 address, its IPv6 one where it has one, and the public address STUN found. The worker runs full ICE and uses one UDP port number for everything in its session (on IPv4 and IPv6 alike). The client offers receive-only video and audio plus two DataChannels: `input`
(unordered, no retransmits) for the controllers' state, where a lost packet is replaced by the
next and must hold nothing up, and `control` (ordered, reliable) for what must arrive, once:
pause, the client's stats, the link check and the pipeline.

With the offer a client sends its **capabilities**: one complete, versioned document of what it
can decode and show (a row for each video codec: decoded in hardware or not, with a low-latency
mode or not, and the decoder's name; and its display), as Sovereign's clients do
(`SovEmu.Server/src/capabilities.rs`). The server refuses a document of another version with a
message asking the player to update the app, keeps a good one against the sign-in's device
(`sign_in_capabilities`, shown on `signIns`), and logs it with the session. Choosing each
session's codec from it is `codec.rs` (below); a client that sends no document is still served,
with VP9. The web client asks the browser's Media Capabilities about a WebRTC stream of
each codec (`src/lib/capabilities.ts`): `powerEfficient` is its word for hardware, and since a
browser names no decoder and has no low-latency switch, every row says low latency.

**The startup encoder test.** Before it listens, the server runs `sovemu-worker encoders` once
(`SovEmu.Sessions/src/encoders.rs`), as it runs `sovemu-worker gpu` for rendering: an encoder's
presence is not proof that it works. The worker runs each encoder a session could use (libvpx's
VP9, the only one since #348) exactly as a session would, threads included (VP9's speed, threads
and tuning are the server's settings), on a moving picture like a game's at that size: a
2D game's flat tiles and sprites at 256×224 and at 640×448 (a 320×224 picture doubled, as the 2D
systems are sent), a 3D scene at 1280×720. It reports whether each worked and the time a frame
took (colour conversion and the encode). The encoders run one after
another so they do not slow each other, and the whole test has 10 seconds, split evenly. An
encoder still running when its share is up works at the sizes it finished and is too slow at the
one it was on (`too_slow_at`); one that finished none does not work. No game can start before
it has finished. The result is logged (`encoder test`) and shown on the admin's Streaming page.

**Choosing a client's codec** (`SovEmu.Server/src/codec.rs`). When a
client offers, each codec the server has a working encoder for and the client lists a decoder
for is priced in milliseconds a frame: the encoder test's time at the tested size nearest the
game's picture (never an encoder for a game nearer the size it was too slow at), plus the decode
time. The decode time is what that device measured in its last
session with the codec (`device_decode_times`: `SovEmu.Sessions` averages the client's
once-a-second stats and tells the server every 20), and until there is one, a judgement from
what the device declares (4 ms for a hardware decoder with a low-latency mode, a frame more
without one, 6 ms at 640×448 in software). The cheapest wins; prices within a millisecond are a
tie, which goes to the codec encoded on the GPU, then to one decoded in hardware, then to the
first the server lists. With VP9 the only codec, the choice comes down to whether the client
offers it.
The server sends its choice to the worker with the offer (`Request::Offer`'s `codec`), which
answers with that codec alone. The prices are logged (`video codec chosen`) and kept on the
session (`codecChoice`). A measurement changes the codec at the device's next start, never in
the middle of a session.

**Starting rate** (`SovEmu.Worker/src/link.rs`, `SovEmu__Streaming__Probe__Milliseconds`, #243).
Before a new client's stream starts, the worker checks its link. The game waits and no video is
sent, while str0m pads the link toward the stream's ceiling and its send-bandwidth estimate finds
what the link carries. The check ends when the estimate reaches the ceiling, holds steady for
500 ms (from half the budget on), the link shows loss or a rising round trip (the client's
receiver reports, which str0m sums up every 200 ms, and the client's own stats), or the budget
(2 s; 750 ms on the server's own network, where the estimator starts near the ceiling) runs out.
The stream then starts at what `adapt.rs` would leave for video from that estimate (85%, less
the audio, within the floor and ceiling; over TCP to the relay, 60% of that), and the estimator
starts from the measured value. Without it every stream started at `SovEmu__Streaming__Video__Kbps`:
on a slow link several cuts followed, each a stall, and on a fast one ten seconds of a softer
picture. The client is told how the check goes in `0x83` messages (its loading bar's "Checking
your connection") and the result again in the pipeline. How the client is connected is the
worker's alone to say (`link.rs`, `Route`), from the pair ICE nominated (str0m's peer stats, every
200 ms), never from the client's stats: `lan` (a private address, the session's IPv6 /64, or the
server's own machine), `direct`, or through the relay, `relay-udp` or `relay-tcp`, with whose
address each end is. Only the relay knows a client is relayed and how it reaches the relay, so it
says so (`Relay::forwards`): the first time an allocation sends to a session, Play passes the
address the worker sees it at and the transport to that worker (`Request::Relayed`). When the
pair moves, the worker logs it and tells the client again, and a check under way starts over if
the move was onto or off the same network (#391, #393).

**Keyframe requests** (`SovEmu.Worker/src/keyframes.rs`). A client that loses packets it cannot
get resent asks for a keyframe, and in a burst of loss it asks several times within a round trip.
Each keyframe is several times an ordinary frame, so the worker answers a burst with one, and
ignores a request that arrives before the last keyframe could have reached the client: within
the client's reported network round trip of it, at least 50 ms and at most 500 ms (100 ms until
the client has reported one). An answered request whose keyframe never comes is forgotten after
500 ms, so a client is never left asking. The `session health` and `session summary` lines count
keyframes, requests and ignored requests, and give the largest frame.

**Dropouts** (`keyframes.rs`, `adapt.rs`, `SovEmu__Streaming__Video__DropoutKeyframeMilliseconds`). A connected client is
never silent for long: its feedback on what it receives comes many times a second. One that has
been silent for 700 ms and is then heard again was cut off (Wi-Fi, mostly), and it has missed
that much video. Left alone, a browser waits on retransmissions for a second or more before it
asks for a keyframe, and the send-bandwidth estimator, having watched nothing arrive, paces what
follows at a crawl for many seconds. So the worker sends a keyframe at once, returns the bitrate
to what it was when the client was last heard, and starts the estimator again from its estimate
of that moment: a link that was down was not congested. Measured in Chromium with 100 ms of
delay, the picture came back 0.03 s after a 2-second dropout ended, where it had taken 1.3 s on
average and 1.8 s at worst.

**Packet priority** (`SovEmu.Worker/src/priority.rs`, `SovEmu__Streaming__Udp__Dscp`). Each session's socket
marks what it sends with a DSCP value, 34 (AF41, interactive video, as WebRTC marks a picture) by
default. A Wi-Fi access point maps that to its video queue, which is sent ahead of ordinary
traffic, so other use of the network delays a game less. Whatever sits between the server and the
access point may honour the mark, ignore it or clear it; 0 sends packets unmarked.

### Deployment: one Debian container

SovEmu ships as a single self-contained image on Debian (glibc), the same for every host.
(It began on Alpine; it moved because NVIDIA's driver, which most NVIDIA owners run and which
the NVIDIA container toolkit injects into the container, is built for glibc and cannot load on
musl. Mesa in the image still covers AMD, Intel and software rendering.) Everything runs in
that one container:
the server, the per-session worker processes it spawns, and the cores. `tini` is PID 1, so
exited workers are reaped.

- **Cores come prebuilt from a libretro stable release** (the bundle RetroArch ships for Linux
  x86_64), pinned by version and SHA-256 in `scripts/cores.list`; never nightly builds. This
  keeps SovEmu close to official releases without compiling emulators (they were built from
  source until the move to Debian, which musl required). Moving to a newer release is a
  reviewed change of version and hash. The cost: stable releases have no Linux arm64 cores, so
  the image is x86_64 only.
- **GPU drivers are found at run time:** libglvnd's libEGL dispatches to Mesa or to NVIDIA's
  driver, whichever the host provides; the image sets `NVIDIA_DRIVER_CAPABILITIES` so the
  toolkit injects graphics, not only compute.
- **Every shipped core is probed at image build time** (`sovemu-worker probe`), which writes
  `/opt/sovemu/cores/manifest.json`. The server will read it to map file extensions to cores.
- The image runs as uid 1000. What it ships is in `/opt/sovemu` (`bin/`, `cores/`, `web/`,
  `artwork/`), read-only; everything it writes is in the `/sov-data` volume (the database,
  `saves/`, `bios/`, `artwork/`, `cache/`), whose `artwork/` mirrors `/opt/sovemu/artwork`: a file
  there replaces the built-in one at the same path. The library is a read-only mount,
  `/sov-library`.
- The runtime image carries `libvpx` and `libopus` for encoding, from Debian. It carried
  FFmpeg's `libavcodec` (with x264) and the VA-API drivers for H.264 until #336.

### Draft schema

- `users` (id, username, password_hash, role, created_at)
- `identities` (user_id, provider, subject) for signing in with another provider, later
- `auth_sessions` (the browser's sign-in at the server's provider)
- `oauth_clients`, `oauth_authorization_codes`, `oauth_device_grants`, `oauth_access_tokens`,
  `oauth_refresh_tokens`, `oauth_revocation_barriers`: oauth-as's records (`SqliteStorage`)
- `invites`
- `systems`, `cores` (name, system, path, version)
- `roms` (id, system, title, sha1, file_path, size)
- `save_slots` (user, rom, slot, kind = sram | state, file_path, screenshot_path, updated_at)
- `play_sessions` (id, rom, core, user, worker_pid, status, started_at, ended_at)
- `session_players` (session, user, port, role); kept now so multiplayer can be added later
- `input_profiles` (user, rom nullable, device_type, mapping_json)
- `cheats` (rom, user, code, enabled)
- `ra_credentials` (user, encrypted token)

### Latency target

The target is under ~80 ms from button press to photon on a good network. The largest variable costs are frame alignment (up to 16.7 ms), encoding (1–3 ms at native resolution), the client's jitter buffer (reduce it with `playoutDelayHint` on the web and the equivalent native settings on mobile), and the network round trip. Run-ahead (single-instance, per system, `SovEmu__Systems__<id>__RunAhead`, off by default) hides the games' own input lag on the 2D systems, at the cost of the picture running ahead of the sound.

## Open questions

- Which libretro core should be the reference for each system? Proposed: fceumm or Mesen (NES), snes9x (SNES), mGBA (GB/GBA), genesis_plus_gx (Genesis).
- How should workers communicate with the server over IPC: framed messages over a Unix socket, or over the worker's stdin/stdout?
- ~~What sandboxing should workers get: systemd-run scopes, seccomp, or neither?~~ (#282)
  Resource limits, not a syscall sandbox: see [What a worker may use](#what-a-worker-may-use).
  systemd-run scopes would need systemd and its bus inside the container; a cgroup the
  container delegates gives the same limits without either. **No seccomp filter of SovEmu's
  own**: the container runtime's default profile (Docker's, Kubernetes' `RuntimeDefault`)
  already blocks what a game has no business doing, and a stricter per-worker allow-list would
  have to admit what the cores legitimately need (JITs mapping executable memory, GPU drivers'
  `ioctl`s on DRM nodes, NVIDIA's injected driver, Mesa's threads) across 22 cores, Mesa and
  NVIDIA releases, where a missed call kills a game at random. What a compromised core could
  actually reach is files, not syscalls: a worker has no secrets in its environment, but runs as
  the server's user and could read `/sov-data`. That is closed with Landlock (read the cores,
  the library and the BIOS folder; write only the player's save folder), not seccomp: see
  [What a worker may use](#what-a-worker-may-use).

