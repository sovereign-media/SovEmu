---
paths:
  - "SovEmu.Backend/Dockerfile"
  - "SovEmu.Backend/docker-bake.hcl"
  - "SovEmu.Backend/about.*"
  - "SovEmu.Backend/SovEmu.Server/build.rs"
  - ".dockerignore"
  - "compose*.yaml"
  - ".github/**"
  - ".githooks/**"
  - "scripts/**"
---

# The image, compose and CI

## One image

**The deliverable is one self-contained Debian (glibc) x86_64 image**, `SovEmu.Backend/Dockerfile`
(context: the repository root), the same for every host: Mesa in the image drives AMD, Intel and
software rendering, and the NVIDIA container toolkit injects NVIDIA's own driver when there is one.
Never split it into per-GPU images.

Stages: `web` (the web client's released bundle, from `.web/`: never built here, see below); `cores`
(`scripts/install-cores.sh` over `scripts/cores.list`, refusing anything but `linux/amd64`);
`ffmpeg` (libavcodec and libavutil from a pinned FFmpeg release, built for H.264 only: the x264,
VA-API and NVENC encoders and the H.264 decoder the tests use, #236); `toolchain`
(`rust:<ver>-trixie` with Debian's libvpx and libopus, the `ffmpeg` stage's libraries, and the
pinned nextest and cargo-about); `notices` (cargo-about with `about.toml`/`about.hbs`, writing
`third-party-notices.json`); `sources` and `planner` (cargo-chef's recipe: the manifests and the
lockfile); `deps-release` and `build` (release binaries); `test-base`, `deps-test` and `test`
(`cargo nextest run --workspace --profile ci` with Mesa's llvmpipe); `coverage-run` and
`coverage`; and `runtime`. `build` and `test` compile side by side; CI builds both at once with
`docker-bake.hcl`.

**Dependencies compile in layers of their own** (cargo-chef, #245). `deps-release` and
`deps-test` cook the dependencies from the recipe alone, so they stay cached until a manifest or
the lockfile changes; `build` and `test` then compile only SovEmu's crates on top. Nothing that
depends on a source file may go into a `deps-*` stage. Only those two stages are exported in
full to BuildKit's GitHub cache (their own bake targets): the layers after them change with every
commit, and `build` deletes its `target/` so the image's export carries only the binaries.

**Nothing that changes per commit or per target goes into the compile**, so `test` and the image
share one `build` stage and it runs once (#245). The build stamp (`SOVEMU_REVISION`,
`SOVEMU_BUILT`) is written by `runtime` as `/opt/sovemu/bin/build.json`, and the notices are
copied there too; the server reads both beside its binary at startup. Both bake targets pass the
same secrets: a difference between them would split `build` into two compiles.

`runtime` is `debian:trixie-slim` with the codecs' and GL's run-time libraries (libvpx, libopus,
the `ffmpeg` stage's libavcodec with Debian's x264, libva with Intel's and Mesa's VA-API drivers, libglvnd and Mesa GL/EGL, no
Vulkan drivers yet), `tini`, and what the release's cores link (`libxi6`, `libusb-1.0-0`,
`libgomp1` …). It:

- sets `NVIDIA_DRIVER_CAPABILITIES=graphics,video,utility` and runs as uid 1000;
- keeps its binaries (`sovemu-server`, `sovemu-worker`) in `/opt/sovemu/bin`, the web client in
  `/opt/sovemu/web`, and the built-in artwork (`sovemu-server --write-artwork`) in
  `/opt/sovemu/artwork`;
- writes every byte to the `/sov-data` volume and reads the library from `/sov-library`
  (read-only); nothing else in the container is written;
- exposes 8080/tcp (web + API), 50000-50009/udp (one port per game session,
  `SovEmu__Streaming__Udp__Ports`) and 3478/udp+tcp (the built-in TURN relay, always on);
- runs `sovemu-worker probe` over every core at build time (writing
  `/opt/sovemu/cores/manifest.json`), so a core that cannot load fails the build;
- runs `sovemu-server` (`CMD`).

## The web client is a release

The image takes a released bundle of `sovereign-media/SovEmu.Web` (#308), as Sovereign's takes
Sovereign.React's. `scripts/fetch-web.sh [bleeding|vX.Y.Z]` downloads it into `.web/` (gitignored,
in the build context), the `web` stage copies it, and `runtime` puts it at `/opt/sovemu/web` near
the end, so a new bundle rebuilds only the last layers. With no argument it takes what
`versions.json` pins (read only by `scripts/pin.sh`), and checks the asset's SHA-256. CI's image
build takes `bleeding`; a run by hand can name a tag. Which bundle an image carries is its
`media.sovereign.sovemu.web` label and `build.json`'s `web` (`SOVEMU_WEB_RELEASE`). A web release
never starts a build here: a web-only change reaches `bleeding` on the next merge, or a manual run
of CI on `main`, which builds (never retags) and publishes.

## Server releases

A `v*` tag builds a server release (#312): `vX.Y.Z-rc.N` publishes `X.Y.Z-rc.N`, `rc` and
`rc-<UTC stamp>`; `vX.Y.Z` publishes `X.Y.Z`. No `latest`, `X` or `X.Y`, and `sha-<commit>` stays
the merge queue's. It takes the web client `versions.json` pins, never `bleeding`. CI refuses,
before building, a tag of any other shape, one whose X.Y.Z is not the workspace's version
(`SovEmu.Backend/Cargo.toml`), a commit not on `main`, a `vX.Y.Z` on a commit without a
`vX.Y.Z-rc.N`, and a pin that is not a release. The smoke test checks `--version` and the image's
web label against them. Cutting one, in order:

1. Tag the web client (`sovereign-media/SovEmu.Web`) and wait for its release.
2. On a branch: `scripts/pin-web.sh vX.Y.Z` (its tag and SHA-256 into `versions.json`), and the
   workspace version if it moves; merge the pull request.
3. Tag the merged commit `vX.Y.Z-rc.N`; once it has been run, tag the same commit `vX.Y.Z`. `v*`
   tags are never moved: a bad candidate is fixed by `-rc.N+1`.

## Secrets at build time

SovEmu's ScreenScraper developer credentials are the repository secrets `SCREENSCRAPER_DEVID` and
`SCREENSCRAPER_DEVPASSWORD`, passed as BuildKit secrets (`SOVEMU_BUILD_SCREENSCRAPER_*`,
`docker-bake.hcl`) and built in by `SovEmu.Server/build.rs`: never build arguments, never in the
tree. NAS credentials live in `.env` (gitignored and dockerignored; see `.env.example`), read by
`compose.nas.yaml`.

## Compose

`compose.yaml` builds the image, mounts `./data` at `/sov-data` and `./data/roms` read-only at
`/sov-library`, and runs the server. In a container the server cannot see the host's address, so
`SovEmu__Streaming__AdvertiseAddress` (default `127.0.0.1` in compose) must be the address browsers
reach the host on. `compose.gpu.yaml`, `compose.nvidia.yaml` and `compose.nas.yaml` add a GPU or
the NAS library.

```bash
docker build --platform linux/amd64 -f SovEmu.Backend/Dockerfile --target test .   # tests
scripts/fetch-web.sh bleeding      # the web client, before any build of the runtime image
docker compose build && docker compose run --rm sovemu sovemu-worker probe
scripts/fetch-free-roms.sh && docker compose up --build     # then open http://localhost:8080
```

## CI and hooks

CI (`.github/workflows/ci.yml`) lints the backend (`Backend (lint)`: fmt and clippy), runs its
tests once in the container's `test` stage, builds the web client's `main` against the schema, and runs coverage on
`main` and by hand, and on `main` publishes the image to GHCR as `bleeding` and
`bleeding-<UTC stamp>`. Nothing in CI runs on macOS. The pre-push hook (`.githooks/pre-push`) runs the
same checks for whatever a push changes.

**Each commit's image is built once** (#245). The merge queue builds and tests the commit `main`
will get and pushes it as `sha-<commit>`; the push to `main` retags that image as `bleeding`
(`docker buildx imagetools create`) without compiling. `main` builds only when that image is
missing (a push that skipped the queue) or when the dependency layers for this `Cargo.lock`, the
manifests and the Dockerfile are not exported yet: it then builds `ci-deps`, which exports them,
and saves a small marker (`deps-exported-<key>`) that the next push looks up. Only `main`'s cache
entries can be read by every branch, so only `main` exports them; pull requests and the queue read
them.

## Never commit

Cores, ROMs, BIOS files or data: `cores/`, `roms/`, `system/` and `data/` are gitignored.
`scripts/fetch-cores.sh` downloads cores for local testing, `scripts/fetch-free-roms.sh` freely
licensed homebrew, chosen as [test-roms.md](test-roms.md) says (Artemio's 240p Test Suite first).

## Codecs

**SovEmu builds its own FFmpeg, for H.264 only** (`ffmpeg` stage). Never install Debian's
`libavcodec61` or `libavcodec-dev` in the image or the toolchain: it brings every codec Debian
builds (~90 MB) for three encoders. A new codec or encoder SovEmu.Media opens by name is added to
the stage's `--enable-encoder`/`--enable-decoder` list, or it is missing at run time
(`avcodec_find_encoder_by_name` returns null). Moving FFMPEG_VERSION also moves the About page's
entry (`about.rs`; a test checks they agree).
