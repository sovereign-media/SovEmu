---
paths:
  - "SovEmu.Backend/SovEmu.Protocol/**"
  - "SovEmu.Backend/SovEmu.Server/schema.graphql"
  - "SovEmu.Backend/SovEmu.Api/**"
  - "SovEmu.Backend/SovEmu.Controllers/**"
  - "SovEmu.Backend/SovEmu.Play/src/controllers.rs"
  - "SovEmu.Backend/SovEmu.Play/src/display_filters.rs"
  - "SovEmu.Android/core/**"
  - "SovEmu.iOS/Packages/SovEmuKit/**"
  - "docs/CONTROLLERS.md"
  - "docs/GAMEPLAY.md"
  - "docs/DISPLAY_FILTERS.md"
  - "docs/display-filters.glsl"
---

# What every client shares

Three things exist once per client (web, Android, iOS) and once on the server. A change to any of
them changes all four together: a PR in each repository it touches.

## The GraphQL schema

`SovEmu.Backend/SovEmu.Server/schema.graphql` is checked in; a test fails when it drifts
(`UPDATE_SCHEMA=1 cargo test -p sovemu-server schema_file`). Then:

- **Web** (`SovEmu.Web`): `npm run schema:sync` there copies it to its `schema.graphql` and
  writes `src/graphql-env.d.ts` (both committed); the build checks every document against it.
  CI's `Web client (Vite)` job here builds the web client's `main` against this commit's schema,
  so a change it cannot take (a field it reads removed) fails before it merges: change the web
  client first.
- **Android**: `./gradlew :core:syncSchema` copies it to `core/src/main/graphql/schema.graphqls`;
  Apollo checks every operation.
- **iOS**: `scripts/sync-schema.sh` copies it to `SovEmuKit/GraphQL/schema.graphqls` and runs
  Apollo iOS codegen, which checks every operation in `GraphQL/operations.graphql`.

## The gameplay contract

[docs/GAMEPLAY.md](../../docs/GAMEPLAY.md) is how a client plays a game: starting it
(`beginSession`, `startProgress`), connecting, the `input` channel (the controller state `0x10`
and its ack `0x90`) and the `control` channel (JSON text: `pause`, `facts`, `stats`; `link`,
`pipeline`). The reference is `SovEmu.Protocol` (`controller.rs`, `control.rs`); the web
client's `src/lib/protocol.ts`, Android's `core/.../Protocol.kt` and iOS's
`SovEmuKit/Protocol.swift` implement it. `SovEmu.Protocol/vectors.json` holds encoded examples of
every message, and each implementation's tests check against it (reading it, or a byte-for-byte
copy). Change the document, the vectors and every implementation together.

The contract is not stable yet (no version guarantee, and no older revision is kept), but
unknown message types, JSON keys and enum values are always ignored, so either side can add one.
`SovEmu.Protocol` is the contract and nothing else: what the server and its workers say to each
other is `SovEmu.Ipc`, and the worker's `client.rs` is the only code that knows the channels and
their formats.

## Controllers

Described once, in [docs/CONTROLLERS.md](../../docs/CONTROLLERS.md): IDs (known models such as
`xbox` and `dualsense`, else `pad:<vendor>:<product>`), the positional input names, labels,
defaults, hotkeys and players. The web client (`src/lib/controllers.ts`), Android
(`Controllers.kt`) and iOS (`Controllers.swift`) each implement it, and the server's
`SovEmu.Controllers` is it in Rust (the checks every mapping passes); `SovEmu.Play`'s
`controllers.rs` stores each user's mappings per controller ID.
Change the document and every implementation together.

## Display filters

Described once, in [docs/DISPLAY_FILTERS.md](../../docs/DISPLAY_FILTERS.md), with the shader
itself in [docs/display-filters.glsl](../../docs/display-filters.glsl): the filters, their order
and labels, and the cost every filter has to fit (one pass, at most five reads per pixel, no
render target or frame history). The web client and Android use the shader as it is (a
byte-for-byte copy); iOS translates it to Metal. The server (`SovEmu.Play`'s `display_filters.rs`) only keeps
each user's choice per system. A filter that cannot be drawn that cheaply is not added.

## Admin screens are web-only

The apps get schema changes, never admin screens (jobs, resources, server status).
