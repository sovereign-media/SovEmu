# syntax=docker/dockerfile:1
#
# The SovEmu image: Debian (glibc), x86_64, self-contained. Build from the repository root:
#
#   docker build --platform linux/amd64 -f SovEmu.Backend/Dockerfile -t sovemu .
#   docker build --platform linux/amd64 -f SovEmu.Backend/Dockerfile --target test .   # tests
#
# x86_64 only: the cores come from a libretro stable release, which has no Linux arm64 cores.
# On an arm64 machine (a Mac) Docker builds and runs it under x86_64 emulation.
#
# The container runs `sovemu-server` (web client + API on 8080), which starts one
# `sovemu-worker session` per game, each streaming WebRTC on its own UDP port (50000-50009).
#
# Base: none (`FROM scratch`, #272). The packages are Debian trixie's, installed with
# --no-install-recommends in the `rootfs` stage, which copies out every file of them and of what
# they depend on (scripts/runtime-rootfs.sh): the image has no shell, apt or coreutils, only what
# SovEmu runs. `docker exec … sh` finds nothing to run; `sovemu-server --health-check` is the
# container's health check.
#
# Why Debian: GPU rendering has to work with whatever driver the host runs. Mesa (in the image)
# covers AMD, Intel and software rendering; NVIDIA's own driver is injected at run time by the
# NVIDIA container toolkit, and its libraries are glibc builds. With glibc and libglvnd here,
# the worker's EGL loads whichever vendor is present, and the same image serves every host.
#
# Cores come prebuilt from a libretro stable release, pinned by version and SHA-256 in
# scripts/cores.list (`cores` stage). The final stage runs `sovemu-worker probe` over every
# core, so a core that cannot be loaded fails the image build rather than a player's session.
#
# The web client is not built here: it is a released bundle of sovereign-media/SovEmu.Web, which
# scripts/fetch-web.sh downloads into ./.web before the build (CI does it; run it by hand before a
# local `docker build` or `docker compose build`). A bleeding build takes that repository's
# `bleeding`, a release the version versions.json pins (#308). The same Rust process serves it
# beside the API.

ARG DEBIAN_RELEASE=trixie
# Also the workspace's `rust-version` (SovEmu.Backend/Cargo.toml): move them together.
ARG RUST_VERSION=1.100

## ---- web: the web client, a released bundle -------------------------------------------------
# What scripts/fetch-web.sh put in ./.web: a missing ./.web fails here ("/.web": not found), a
# folder without index.html on the test below. Nothing else reads it, so a new bundle rebuilds
# only the runtime's last layers.
FROM debian:${DEBIAN_RELEASE}-slim AS web
COPY .web/ /web/
RUN test -f /web/index.html \
    || { echo "./.web has no index.html: run scripts/fetch-web.sh before building the image" >&2; exit 1; }

## ---- cores: libretro cores from a stable release ---------------------------------------------
# Independent of the Rust sources, so it stays cached until scripts/cores.list changes.
FROM debian:${DEBIAN_RELEASE}-slim AS cores
ARG TARGETARCH
RUN [ "${TARGETARCH:-amd64}" = amd64 ] || { \
        echo "SovEmu's cores come from libretro's stable x86_64 release: build with --platform linux/amd64" >&2; \
        exit 1; }
# 7zip: the release bundle. git: the data folders. (The release's cores come stripped.)
RUN apt-get update \
    && apt-get install -y --no-install-recommends -o Acquire::Retries=5 -o Acquire::http::Timeout=30 \
        bash ca-certificates curl git 7zip \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY scripts/cores.list scripts/install-cores.sh ./
RUN ./install-cores.sh --out /out/cores

## ---- openbios: a free PlayStation BIOS, built from source ----------------------------------------
# OpenBIOS (MIT), at the commit scripts/cores.list pins, for the regions the admin has no
# PlayStation BIOS for: Beetle PSX boots it under the regional names (scripts/install-openbios.sh).
# Its own stage, so the MIPS cross compilers never reach the image.
FROM debian:${DEBIAN_RELEASE}-slim AS openbios
RUN apt-get update \
    && apt-get install -y --no-install-recommends -o Acquire::Retries=5 -o Acquire::http::Timeout=30 \
        bash ca-certificates git make gcc-mipsel-linux-gnu g++-mipsel-linux-gnu \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY scripts/cores.list scripts/install-openbios.sh ./
RUN ./install-openbios.sh --out /out/system

## ---- toolchain: Rust and the build dependencies ---------------------------------------------------
# Everything the compiles need but SovEmu's sources, so the dependency stages below (`deps-release`,
# `deps-test`) depend on it and on the cargo-chef recipe only, never on a source file (#245).
FROM rust:${RUST_VERSION}-${DEBIAN_RELEASE} AS toolchain
# libclang-dev: bindgen. cmake: aws-lc (str0m's DTLS). libvpx-dev, libopus-dev: the codecs
# SovEmu.Media links.
RUN apt-get update \
    && apt-get install -y --no-install-recommends -o Acquire::Retries=5 -o Acquire::http::Timeout=30 clang libclang-dev cmake pkg-config libvpx-dev libopus-dev \
    && rm -rf /var/lib/apt/lists/*
# No incremental compilation (a one-off build gains nothing from it, and its files would bloat the
# cached layers); tests keep line tables, enough for a backtrace, not full debug info.
ENV CARGO_TERM_COLOR=always \
    CARGO_INCREMENTAL=0 \
    CARGO_PROFILE_DEV_DEBUG=line-tables-only
# cargo-about, which lists the licences of the crates the image is built from (`notices`), and
# cargo-chef, which compiles the dependencies apart from SovEmu's own crates (`deps-*`): their
# released binaries, pinned and checked.
ARG CARGO_ABOUT_VERSION=0.9.3
ARG CARGO_ABOUT_SHA256=3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4
ARG CARGO_CHEF_VERSION=0.1.78
ARG CARGO_CHEF_SHA256=aca691abfbfbbe00d482e0ed2249eec3091b65e96a0ce92947fb5b254d48b16d
RUN curl -sSfL --retry 5 -o /tmp/cargo-about.tar.gz \
        "https://github.com/EmbarkStudios/cargo-about/releases/download/${CARGO_ABOUT_VERSION}/cargo-about-${CARGO_ABOUT_VERSION}-x86_64-unknown-linux-musl.tar.gz" \
    && echo "${CARGO_ABOUT_SHA256}  /tmp/cargo-about.tar.gz" | sha256sum -c - \
    && tar xzf /tmp/cargo-about.tar.gz --strip-components=1 -C /usr/local/cargo/bin \
        "cargo-about-${CARGO_ABOUT_VERSION}-x86_64-unknown-linux-musl/cargo-about" \
    && rm /tmp/cargo-about.tar.gz \
    && curl -sSfL --retry 5 -o /tmp/cargo-chef.tar.xz \
        "https://github.com/LukeMathWalker/cargo-chef/releases/download/v${CARGO_CHEF_VERSION}/cargo-chef-x86_64-unknown-linux-musl.tar.xz" \
    && echo "${CARGO_CHEF_SHA256}  /tmp/cargo-chef.tar.xz" | sha256sum -c - \
    && tar xJf /tmp/cargo-chef.tar.xz --strip-components=1 -C /usr/local/cargo/bin \
        cargo-chef-x86_64-unknown-linux-musl/cargo-chef \
    && rm /tmp/cargo-chef.tar.xz
WORKDIR /src

## ---- sources and the recipe ---------------------------------------------------------------------------
FROM toolchain AS sources
COPY SovEmu.Backend/ ./

# The recipe: the workspace's manifests and lockfile, which is all the dependency stages see. It is
# written again for every commit, but its content (and so the stages that copy it) only changes
# with a Cargo.toml or Cargo.lock.
FROM sources AS planner
RUN cargo chef prepare --recipe-path /recipe.json

## ---- notices: the crates' licences, listed again from the lockfile --------------------------------
# cargo-about (`about.toml`'s accepted licences: any other fails the build) writes the list the
# runtime stage puts beside the server binary, which reads it there, so the image always ships the
# current one; the committed copy, built in, is a local build's. Nothing compiles it in, so the
# release build never waits for it.
FROM sources AS notices
RUN --mount=type=cache,id=cargo-registry-notices,target=/usr/local/cargo/registry \
    mkdir -p /out \
    && cargo about generate --locked -c about.toml about.hbs -o /out/third-party-notices.json

## ---- deps-release and build: the release binaries -----------------------------------------------
# The dependencies, compiled from the recipe alone, so this layer (and its registry) stays cached
# until the lockfile or a manifest changes; CI keeps it in BuildKit's GitHub cache (the
# `deps-release` bake target). Then `build` compiles only SovEmu's own crates on top of it.
FROM toolchain AS deps-release
# No debug info: the binaries are stripped of it in `build`, so generating the line tables
# (`debug = "line-tables-only"` in the workspace's release profile, which local release builds
# keep) cost about 7% of the compile for nothing (#245). Symbol names stay for backtraces.
ENV CARGO_PROFILE_RELEASE_DEBUG=0
COPY --from=planner /recipe.json /recipe.json
RUN cargo chef cook --release --locked -p sovemu-worker -p sovemu-server --recipe-path /recipe.json

# One compile for the test suite's wait and the image both: nothing here varies by target or by
# commit (the build stamp is written by the runtime stage), so a bake of both runs it once.
FROM deps-release AS build
COPY SovEmu.Backend/ ./
# SovEmu's own ScreenScraper developer credentials, built into the server (`build.rs`) so a
# released image needs only the admin's ScreenScraper account. BuildKit secrets, never build
# arguments: they reach this one compile as variables and stay out of the image's history and
# layers. CI passes them (docker-bake.hcl); without them (a local build, a fork) none are built
# in, and SovEmu__Metadata__ScreenScraper__DevId/_DEVPASSWORD can still be set at run time.
RUN --mount=type=secret,id=screenscraper_devid,env=SOVEMU_BUILD_SCREENSCRAPER_DEVID \
    --mount=type=secret,id=screenscraper_devpassword,env=SOVEMU_BUILD_SCREENSCRAPER_DEVPASSWORD \
    cargo build --release --locked -p sovemu-worker -p sovemu-server \
    && install -D target/release/sovemu-worker /out/sovemu-worker \
    && install -D target/release/sovemu-server /out/sovemu-server \
    # Drop any debug info that still comes in (the standard library's) but keep symbol names.
    && strip --strip-debug /out/sovemu-worker /out/sovemu-server \
    # Only the binaries leave this stage: without target/ its layer is small, and the image's
    # cache export carries no compiled crates.
    && rm -rf target

## ---- test: the full test suite (not part of the shipped image) ---------------------------------
FROM toolchain AS test-base
# Files tests check the sources against, at the places they sit relative to the sources in the
# repository: the core list (SovEmu.Library's licence table, `cores.rs`) and the README (every
# setting has a row in its table, SovEmu.Server's `configuration.rs`).
COPY scripts/cores.list /scripts/cores.list
COPY README.md /README.md
# Mesa (EGL through libglvnd, desktop GL and GLES, llvmpipe): the GPU-rendering tests draw with
# the software renderer here, as a server without a GPU would.
RUN apt-get update \
    && apt-get install -y --no-install-recommends -o Acquire::Retries=5 -o Acquire::http::Timeout=30 libegl1 libegl-mesa0 libgl1 libgles2 libgl1-mesa-dri \
    && rm -rf /var/lib/apt/lists/*
# cargo-nextest, the test runner (SovEmu.Backend/.config/nextest.toml): its released binary, pinned
# and checked, rather than `cargo install`.
ARG NEXTEST_VERSION=0.9.152
ARG NEXTEST_SHA256=d039b43c3e0958441b6ad0a39c8884d018b3d2e8fb9928f209074b1100b5e17a
RUN curl -sSfL --retry 5 -o /tmp/nextest.tar.gz \
        "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-${NEXTEST_VERSION}/cargo-nextest-${NEXTEST_VERSION}-x86_64-unknown-linux-gnu.tar.gz" \
    && echo "${NEXTEST_SHA256}  /tmp/nextest.tar.gz" | sha256sum -c - \
    && tar xzf /tmp/nextest.tar.gz -C /usr/local/cargo/bin \
    && rm /tmp/nextest.tar.gz

# The test build's dependencies, from the recipe alone, as `deps-release` (bake target `deps-test`).
FROM test-base AS deps-test
COPY --from=planner /recipe.json /recipe.json
RUN cargo chef cook --locked --workspace --all-targets --recipe-path /recipe.json

FROM deps-test AS test
COPY SovEmu.Backend/ ./
# Compiled beside the release build, but run after it: some tests time the emulator (fast-forward
# must be several times faster than normal play), and a release link on the same cores would
# slow them. Copying from `build` makes BuildKit wait for it before the tests run.
# With the test core, the stand-in core the tests load: SovEmu.TestCore/locate.rs builds it on first
# use, the same way, and every test that loads it waited on that compile while the suite ran
# (half the suite's time: 39 s against 19 s with it built, #245). Built here, the tests find it
# ready and locate.rs's own build has nothing to do.
RUN cargo nextest run --workspace --locked --no-run \
    && cargo build --locked -p sovemu-test-core --features sovemu-libretro-ffi/frontend
COPY --from=build /out/sovemu-server /tmp/release-built
RUN rm /tmp/release-built && cargo nextest run --workspace --locked --profile ci

## ---- coverage: the test suite's line coverage (CI's Coverage job; not part of the image) -------
# The same tests as `test`, instrumented by cargo-llvm-cov, in a target cache of their own. It
# reports, never gates: a test that fails here (an instrumented build is slower, and some tests
# time the emulator) still leaves a report, and `test` is what must pass.
FROM test-base AS coverage-run
ARG CARGO_LLVM_COV_VERSION=0.9.2
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    rustup component add llvm-tools-preview \
    && cargo install cargo-llvm-cov --locked --version "${CARGO_LLVM_COV_VERSION}"
COPY SovEmu.Backend/ ./
# The stand-in core the tests load (SovEmu.TestCore) is test equipment: left out of the reports.
ENV COVERAGE_IGNORE='SovEmu\.TestCore/'
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=target-coverage,target=/src/target \
    mkdir -p /out \
    && cargo llvm-cov nextest --workspace --locked --ignore-run-fail \
         --ignore-filename-regex "$COVERAGE_IGNORE" --lcov --output-path /out/lcov.info \
    && cargo llvm-cov report --ignore-filename-regex "$COVERAGE_IGNORE" --summary-only \
         > /out/summary.txt \
    && cargo llvm-cov report --ignore-filename-regex "$COVERAGE_IGNORE" --html --output-dir /out

# Only the reports: `docker buildx bake coverage` writes them to ./coverage.
FROM scratch AS coverage
COPY --from=coverage-run /out/ /

## ---- rootfs: what the image runs, gathered for `runtime` -----------------------------------
# Debian's packages, installed here and copied out file by file (scripts/runtime-rootfs.sh: every
# file of these packages and of what they depend on, never apt, dpkg, perl or a shell), to /rootfs,
# which `runtime` takes whole (#272).
# libstdc++6, libgomp1: the C++ cores (and flycast's OpenMP). libxi6, libusb-1.0-0: linked by
# the release's Dolphin (for input devices SovEmu never gives it). libvpx9, libopus0: VP9 and Opus
# encoding, on the CPU (nothing encodes on a GPU: H.264, and with it FFmpeg, VA-API and NVENC, was
# removed, #336). tini: PID 1, so the per-session workers are reaped. libpng, zstd, xz: the 3D cores'
# texture and disc-image formats. tzdata: the time zones, so `TZ` (America/Chicago) gives log lines
# local times. libc-bin: ldconfig and its configuration, which the NVIDIA container toolkit runs
# after adding its driver's libraries.
# GPU rendering: libglvnd (libegl1, libgl1, libgles2) dispatches to a vendor. Mesa's is here
# (libegl-mesa0, libgl1-mesa-dri: AMD radeonsi, Intel iris/crocus, nouveau, and llvmpipe, the
# software renderer used without a GPU). NVIDIA's is added by the NVIDIA container toolkit when
# the host has one. Mesa's Vulkan drivers (mesa-vulkan-drivers, ~80 MB) are left out until a
# shipped core renders with Vulkan.
FROM debian:${DEBIAN_RELEASE}-slim AS rootfs
COPY scripts/runtime-rootfs.sh /usr/local/bin/runtime-rootfs.sh
RUN packages="ca-certificates tini tzdata libc-bin libstdc++6 libgomp1 \
        libxi6 libusb-1.0-0 \
        libvpx9 libopus0 libpng16-16t64 libzstd1 liblzma5 \
        libegl1 libegl-mesa0 libgl1 libgles2 libgl1-mesa-dri" \
    && apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends -o Acquire::Retries=5 -o Acquire::http::Timeout=30 $packages \
    && rm -rf /var/lib/apt/lists/* \
    && runtime-rootfs.sh /rootfs $packages

## ---- stamp: which build this is ---------------------------------------------------------------------
# The version CI publishes (`0.1.0-bleeding.20261201165140`, `0.1.0-rc.1`, `0.1.0`), the commit and
# its time, which CI passes (docker-bake.hcl), for the About page and the apps' Account screen; the
# server reads it beside its binary (SovEmu.Server about.rs). Empty in a local build.
# SOVEMU_WEB_RELEASE is the web bundle's release (`v0.1.0`, `bleeding@<commit>`), which
# scripts/fetch-web.sh reports. Written here, where there is a shell, and copied last.
FROM debian:${DEBIAN_RELEASE}-slim AS stamp
ARG SOVEMU_VERSION=""
ARG SOVEMU_REVISION=""
ARG SOVEMU_BUILT=""
ARG SOVEMU_WEB_RELEASE=""
RUN printf '{"version":"%s","revision":"%s","built":"%s","web":"%s"}\n' \
        "$SOVEMU_VERSION" "$SOVEMU_REVISION" "$SOVEMU_BUILT" "$SOVEMU_WEB_RELEASE" \
    > /build.json

## ---- runtime ------------------------------------------------------------------------------------
# No base image: the gathered Debian files, then SovEmu's, layer by layer from the ones that change
# least, so a new commit or web bundle rebuilds only the last layers. No shell, so every RUN below
# is exec form and starts a SovEmu binary.
FROM scratch AS runtime
COPY --from=rootfs /rootfs/ /
COPY --from=cores /out/cores/ /opt/sovemu/cores/
# Beside the cores' shared data, so every session's system folder has it (SovEmu.Worker sysdir.rs).
COPY --from=openbios /out/system/ /opt/sovemu/cores/system/
COPY --from=build /out/sovemu-worker /out/sovemu-server /opt/sovemu/bin/
# The crates' licences for the admin About page, read beside the server (SovEmu.Server notices.rs).
COPY --from=notices /out/third-party-notices.json /opt/sovemu/bin/third-party-notices.json

# The runtime (everything the image ships, read-only) is /opt/sovemu: bin/, cores/, web/ and
# artwork/. The data (everything SovEmu writes) is one volume, /sov-data, whose artwork/ has the
# same layout as /opt/sovemu/artwork: a file there replaces the built-in one at the same path. The
# library is its own read-only mount, /sov-library.
# UTC unless the container is given its own (`-e TZ=Europe/London`, compose's TZ, the chart's
# `timezone`, or a cluster's injector such as k8tz).
ENV TZ=UTC \
    PATH=/opt/sovemu/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    SovEmu__Paths__Cores=/opt/sovemu/cores \
    SovEmu__Paths__Web=/opt/sovemu/web \
    SovEmu__Paths__BuiltInArtwork=/opt/sovemu/artwork \
    SovEmu__Paths__Worker=/opt/sovemu/bin/sovemu-worker \
    SovEmu__Paths__Data=/sov-data \
    SovEmu__Paths__Library=/sov-library \
    SovEmu__Streaming__Udp__Ports=50000-50009 \
    # What the NVIDIA container toolkit injects when a GPU is requested: OpenGL/EGL and Vulkan
    # (graphics), not only the default compute and utility. Ignored elsewhere.
    NVIDIA_DRIVER_CAPABILITIES=graphics,utility

# Every shipped core must load with the files gathered above, in the image itself.
RUN ["/opt/sovemu/bin/sovemu-worker", "probe", "--out", "/opt/sovemu/cores/manifest.json"]
# And GL must draw: Mesa's drivers are opened at run time, never linked, so only drawing shows
# they are all here. With no GPU in the build, that is llvmpipe.
RUN ["/opt/sovemu/bin/sovemu-worker", "gpu", "--require"]
# The built-in artwork: backgrounds, system photos, the menus' music and the ESRB's rating icons,
# as files from SovEmu.Backend/artwork (never compiled into the server, #376), and the `sovemu`
# decorations, drawn by the server's own code. The admin's own go at the same paths in
# /sov-data/artwork (and SovEmu__Decorations__Directories, SovEmu__Appearance__BackgroundDirectories).
COPY SovEmu.Backend/artwork/ /opt/sovemu/artwork/
RUN ["/opt/sovemu/bin/sovemu-server", "--write-artwork", "/opt/sovemu/artwork"]

# The web client, near the end: it changes apart from the server, and nothing above reads it.
COPY --from=web /web/ /opt/sovemu/web/

# Which build this is (the `stamp` stage), last, so a new commit changes only this layer.
COPY --from=stamp /build.json /opt/sovemu/bin/build.json

ARG SOVEMU_VERSION=""
ARG SOVEMU_REVISION=""
ARG SOVEMU_BUILT=""
ARG SOVEMU_WEB_RELEASE=""

# The image's OCI metadata: what GHCR shows on the package page (description, licence, source),
# and what `docker inspect` answers without running anything. The fixed values are here, so a
# local build carries them too. The build's own values come from the arguments above, and are empty
# in a local build. A LABEL adds no layer and no RUN follows it, so nothing cached changes. No
# base.name: the image is built from scratch, its Debian files gathered in `rootfs`.
LABEL org.opencontainers.image.title="SovEmu" \
      org.opencontainers.image.description="Self-hosted console emulation: a Rust server runs libretro cores and streams them to web, Android and Apple TV clients over WebRTC." \
      org.opencontainers.image.vendor="Sovereign Media" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later" \
      org.opencontainers.image.url="https://sovemu.com" \
      org.opencontainers.image.documentation="https://sovemu.com/docs/getting-started" \
      org.opencontainers.image.source="https://github.com/sovereign-media/SovEmu" \
      org.opencontainers.image.created="${SOVEMU_BUILT}" \
      org.opencontainers.image.revision="${SOVEMU_REVISION}" \
      org.opencontainers.image.version="${SOVEMU_VERSION}" \
      media.sovereign.sovemu.web="${SOVEMU_WEB_RELEASE}"

USER sovemu
WORKDIR /sov-data
VOLUME ["/sov-data"]
# 8080: the web client and API. 50000-50009/udp: one port per concurrent game session.
# 3478 is the built-in TURN relay, always on, over UDP and TCP.
EXPOSE 8080/tcp 50000-50009/udp 3478/udp 3478/tcp
ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["sovemu-server"]
