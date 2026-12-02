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
`openbios` (OpenBIOS, the free PlayStation BIOS, built from source with Debian's MIPS cross
compilers by `scripts/install-openbios.sh`, at the commit `scripts/cores.list` pins);
`toolchain` (`rust:<ver>-trixie` with Debian's libvpx and libopus, and the pinned nextest and
cargo-about); `notices` (cargo-about with `about.toml`/`about.hbs`, writing
`third-party-notices.json`); `sources` and `planner` (cargo-chef's recipe: the manifests and the
lockfile); `deps-release` and `build` (release binaries); `test-base`, `deps-test` and `test`
(`cargo nextest run --workspace --profile ci` with Mesa's llvmpipe); `coverage-run` and
`coverage`; `rootfs` and `stamp`; and `runtime`. `build` and `test` compile side by side; CI builds both at once with
`docker-bake.hcl`.

**Dependencies compile in layers of their own** (cargo-chef, #245). `deps-release` and
`deps-test` cook the dependencies from the recipe alone, so they stay cached until a manifest or
the lockfile changes; `build` and `test` then compile only SovEmu's crates on top. Nothing that
depends on a source file may go into a `deps-*` stage. Only those two stages are exported in
full to BuildKit's GitHub cache (their own bake targets): the layers after them change with every
commit, and `build` deletes its `target/` so the image's export carries only the binaries.

**Nothing that changes per commit or per target goes into the compile**, so `test` and the image
share one `build` stage and it runs once (#245). The build stamp (`SOVEMU_VERSION`, `SOVEMU_REVISION`,
`SOVEMU_BUILT`) is written by `stamp` and copied last into `runtime` as `/opt/sovemu/bin/build.json`, and the notices are
copied there too; the server reads both beside its binary at startup. Both bake targets pass the
same secrets: a difference between them would split `build` into two compiles.

`runtime` is `FROM scratch` (#272): `rootfs` (`debian:trixie-slim`) installs the codecs' and GL's
run-time libraries (libvpx, libopus, libglvnd and Mesa GL/EGL, no Vulkan drivers yet), `tini`,
`libc-bin` (ldconfig, for the NVIDIA container toolkit) and what the release's cores link
(`libxi6`, `libusb-1.0-0`, `libgomp1` …), and `scripts/runtime-rootfs.sh` copies every file of
those packages and of their dependencies to `/rootfs` (whole packages, because Mesa opens its
drivers at run time), leaving out what only maintainer scripts use (debconf, perl, dpkg, a shell,
coreutils). It writes users, the linker's cache and the CA bundle, and each package's dpkg record
in `/var/lib/dpkg/status.d` for scanners. A new run-time package goes in `rootfs`'s list. **The
image has no shell**: every `RUN` in `runtime` is exec form and starts a SovEmu binary, and
anything that needs a file out of it uses `docker cp`. `stamp` writes `build.json`. `runtime`:

- sets `NVIDIA_DRIVER_CAPABILITIES=graphics,video,utility` and runs as uid 1000;
- keeps its binaries (`sovemu-server`, `sovemu-worker`) in `/opt/sovemu/bin`, the web client in
  `/opt/sovemu/web`, and the built-in artwork (`SovEmu.Backend/artwork`, copied, and the
  decorations `sovemu-server --write-artwork` draws) in `/opt/sovemu/artwork`;
- writes every byte to the `/sov-data` volume and reads the library from `/sov-library`
  (read-only); nothing else in the container is written;
- exposes 8080/tcp (web + API), 50000-50009/udp (one port per game session,
  `SovEmu__Streaming__Udp__Ports`) and 3478/udp+tcp (the built-in TURN relay, always on);
- runs `sovemu-worker probe --out /opt/sovemu/cores/manifest.json` over every core and
  `sovemu-worker gpu --require` (llvmpipe) at build time, in the scratch image itself, so a core
  that cannot load or a GL driver file left out fails the build;
- runs `sovemu-server` (`CMD`); `sovemu-server --health-check` is the health check (compose's).

## Metadata

The image's OCI labels are what GHCR shows on the package page and what `docker inspect` answers
without running anything. The fixed ones (title, description, vendor, `licenses`
AGPL-3.0-or-later, `url` and `documentation` on sovemu.com, `source`; no `base.name`, as
there is no base image) are a `LABEL` at the end of `runtime`, so a local build carries them too; the build's own (`created` the
commit's time, `revision`, `version`, and `media.sovereign.sovemu.web`) come from the build
arguments CI passes through `docker-bake.hcl` (`SOVEMU_BUILT`, `SOVEMU_REVISION`,
`SOVEMU_VERSION`, `SOVEMU_WEB_RELEASE`), empty in a local build. The `LABEL` stays after the
last `RUN`: a label adds no layer, and nothing cached may depend on a per-build value. CI's Build
stamp step works out the stamp once (the commit's time, `yyyymmddHHMMSS`; a run by hand's own
time) and the version: the tag's for a release, else the latest release's with the stamp
(`0.1.0-bleeding.<stamp>`; the workspace's before there is a release), the same stamp as its `bleeding-<stamp>` or `rc-<stamp>` tag. The
smoke test fails a build whose labels are not this build's.

**GHCR's package page reads the index's annotations, never the labels.** A tag made by
`docker buildx imagetools create` points at an OCI index even for one platform, and an index
without annotations shows no description. So every publish (the queue's `sha-<commit>`, main's
`bleeding` tags, a release's) ends in `scripts/publish-image.sh`, which points the tags at an
index annotated with the image's `org.opencontainers.image.*` labels, by digest, and fails
unless the published index's description is the image's. Never push a published tag any other way. No
provenance or SBOM attestations are attached: as in Sovereign, they would appear on GHCR as
extra `unknown/unknown` platforms.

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
before building, a tag of any other shape, a commit not on `main`, a `vX.Y.Z` on a commit without
a `vX.Y.Z-rc.N`, and a pin that is not a release.

**The tag is the only place a release's version is set.** It reaches the server through
`build.json` (`SOVEMU_VERSION`), which `--version`, `buildInfo` (the About page), telemetry and
backups read at run time (`sovemu_ops::about::stamp`); nothing is compiled in, and the
workspace's version (`SovEmu.Backend/Cargo.toml`) is only a local build's and is never bumped for
a release. The smoke test checks `--version` is exactly the tag's and the image's web label the
pin. Once the image is published, the `release` job creates the GitHub release
(`release-publish.yml`): `docker pull` and the web client above notes GitHub generates from the
merged pull requests since the previous `vX.Y.Z` (filtered by `.github/release.yml`); an rc is a
prerelease. `release-tag.yml` and `release-publish.yml` are reusable: SovEmu.Android's releases
call them too (each repository versions on its own). Cutting one, in order:

1. Tag the web client (`sovereign-media/SovEmu.Web`) and wait for its release.
2. On a branch: `scripts/pin-web.sh vX.Y.Z` (its tag and SHA-256 into `versions.json`); merge the
   pull request.
3. Tag the merged commit `vX.Y.Z-rc.N`; once it has been run, tag the same commit `vX.Y.Z`. `v*`
   tags are never moved: a bad candidate is fixed by `-rc.N+1`.

## Secrets at build time

SovEmu's ScreenScraper developer credentials are the repository secrets `SCREENSCRAPER_DEVID` and
`SCREENSCRAPER_DEVPASSWORD`, passed as BuildKit secrets (`SOVEMU_BUILD_SCREENSCRAPER_*`,
`docker-bake.hcl`) and built in by `SovEmu.Server/build.rs`: never build arguments, never in the
tree.

## Compose

`compose.yaml` builds the image, mounts `./sovemu-data` at `/sov-data` and `./sovemu-data/roms` read-only at
`/sov-library`, and runs the server. In a container the server cannot see the host's address, so
`SovEmu__Streaming__AdvertiseAddress` (default `127.0.0.1` in compose) must be the address browsers
reach the host on. A GPU or a NAS library is a few lines added to `compose.yaml`, which the
docs show (3D Systems and the GPU, A Library on a NAS); the repository keeps no override files.

```bash
docker build --platform linux/amd64 -f SovEmu.Backend/Dockerfile --target test .   # tests
scripts/fetch-web.sh bleeding      # the web client, before any build of the runtime image
docker compose build && docker compose run --rm sovemu sovemu-worker probe
scripts/fetch-free-roms.sh && docker compose up --build     # then open http://localhost:8080
```

## CI and hooks

CI (`.github/workflows/ci.yml`) lints the backend (`Backend (lint)`: fmt and clippy), runs its
tests once in the container's `test` stage, builds the web client's `main` against the schema, and runs coverage on
`main` and by hand, and on `main` publishes the image to GHCR (`ghcr.io/sovereign-media/sovemu`,
public, as the repository is) as `bleeding` and `bleeding-<UTC stamp>`. The documentation
(`SovEmu.Docs`) runs that image: a change to its tags changes the docs too. Nothing in CI runs on macOS. The pre-push hook (`.githooks/pre-push`) runs the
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

Cores, ROMs, BIOS files or data: `cores/`, `roms/`, `system/`, `data/` and `sovemu-data/` are gitignored.
`scripts/fetch-cores.sh` downloads cores for local testing, `scripts/fetch-free-roms.sh` freely
licensed homebrew, chosen as [test-roms.md](test-roms.md) says (Artemio's 240p Test Suite first).

## Codecs

**The image has no FFmpeg** (removed with H.264, #336). VP9 and Opus come from Debian's libvpx and
libopus. Never install Debian's `libavcodec61` or `libavcodec-dev`: it brings every codec Debian
builds (~90 MB). A codec that needs FFmpeg again gets a stage of its own, built for exactly the
encoders SovEmu opens, as this image had before #336.
