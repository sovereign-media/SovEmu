# Playing a game: the client contract

How a client plays a game on a SovEmu server: signing in, starting the game, connecting to its
stream, sending input, and what each side reports. The web client, Android and iOS implement it,
and so can a client we did not write. [contracts.md](../.claude/rules/contracts.md) lists it with
what every client shares.

**It is not stable yet.** It may change in any release, and a client we did not write may break
when the server updates; our own clients change with the server. One rule holds already: **a
client and the worker ignore message types, JSON keys and enum values they do not know.**
Versioning with a support window comes once the contract has proven itself (#365).

The words MUST, SHOULD and MAY are used as in RFC 2119.
[`SovEmu.Backend/SovEmu.Protocol/vectors.json`](../SovEmu.Backend/SovEmu.Protocol/vectors.json)
gives encoded examples of every message; each implementation's tests check against them.

## 1. Signing in

Ask the server's `bootstrapConfig` query, which needs no token. It gives the OpenID Connect
issuer, the client ids and every endpoint. A browser signs in as `webClientId` (authorization
code with PKCE). Any other client signs in as a device, as the TV apps do: `deviceClientId`,
with the device grant (show the code, the player approves it at `verificationUri`), or the
password fallback where `passwordEndpoint` is set. Every API call is `POST /graphql` with
`Authorization: Bearer <access token>`; on `UNAUTHENTICATED`, renew the token once and retry.

## 2. Starting a game

1. Make a start id: 8 to 64 letters, digits, `-` or `_` (a UUID will do).
2. `beginSession(gameId, startId, slot)` starts the game and answers at once with its first
   `StartStatus`, which carries `iceServers` for this game's connections (the relay's
   credentials last one to two hours: use these, not older ones; a game already relayed keeps its
   relay after they expire). Build the peer connection and gather its
   candidates now, while the game loads (section 3). Give `slot` to continue from that save (0
   is the auto save): it is loaded before the start is reported ready. A user has one game at
   a time: beginning another ends the one that was running, saving it first.
3. Poll `startProgress(startId)` every 250 ms until `phase` is `READY` or `FAILED`. Phases:
   `STOPPING` (saving the previous game), `LAUNCHING`, `PATCH` (a patched game's patch
   applied), `CORE`, `CONTENT` (with `read` and `total` bytes where known), then `READY` with
   `session`, or `FAILED` with `error`. Each status carries the loading bar: `fraction`,
   `label` and `detail` (section 7). A start is kept for a minute after it finishes.
4. On `READY`, `session` is the `GameSession`: its `id`, the picture's `width`, `height` and
   `fps`, its `discs` and the `disc` in the tray. Send the offer (section 3).

When a poll fails:

- **No answer** (the network, a timeout): poll again. Give up after 60 s without one; the
  server forgets a start a minute after it finishes. The same goes for a `beginSession` whose
  answer is lost: poll, and `NOT_FOUND` then means it never began.
- **An error the server answered** (`NOT_FOUND`, `UNAUTHENTICATED` after renewing): the start
  is over; say so.
- **`beginSession` answered `TOO_MANY_REQUESTS`**: the player has two games starting already,
  or has started ten in the last minute. Nothing began; show the message, and let the player
  try again.
- **`READY` without a `session`**: another start of this player's replaced the game. The start
  is over.

A client that leaves before `READY` SHOULD keep polling until it is, then `stopSession`. A
game no client connects to ends after the idle timeout (`SovEmu__Sessions__IdleTimeoutSeconds`,
300 s), its progress saved.

## 3. Connecting

The client makes the WebRTC offer; the worker answers. Signalling is one request, without
trickle ICE: every candidate is in the offer and the answer, and none follows.

1. A peer connection with the start's `iceServers`, `bundlePolicy: max-bundle` and
   `rtcpMuxPolicy: require`.
2. A receive-only **video** transceiver, then a receive-only **audio** one, in that order.
3. Two DataChannels, opened in-band (not pre-negotiated), before the offer:
   - `input`: `ordered: false`, `maxRetransmits: 0`.
   - `control`: ordered and reliable (the defaults).
4. Create the offer, set it locally, and wait for ICE gathering to complete, at most 1.5 s:
   all of this while the game loads. Once the start is `READY`,
   `sessionOffer(id, sdp, client, capabilities)` with the local description's SDP:
   - `client` names the app and device, for the admin's pages: `android 1.4.0 (Mi TV)`.
   - `capabilities` is the client's whole capabilities document (`ClientCapabilitiesInput`):
     every video codec it can decode, with the decoder, whether it is hardware and has a
     low-latency mode, and its display's size and refresh rate. Send it with every offer.

   The answer is the worker's SDP: set it as the remote description.
5. The game is **connected** once the peer connection is `connected` and both channels are
   open. A channel that closes while the peer connection stays up is a failed connection.

**Media.** Video is VP9, chosen by the server from the capabilities document (the SDP alone
does not decide it); offer each VP9 profile the client decodes (profile 1 carries 4:4:4, which
the server sends by default). Audio is Opus at 48 kHz, as redundant audio (RED) when the offer
has it. A client SHOULD keep its jitter buffers at their minimum (`jitterBufferTarget = 0`
on the web).

**Reconnecting.** A connection that is `failed` or `closed`, `disconnected` for 5 s, or not
connected within 15 s of its offer is closed, and a new one (a new peer connection with the
same `iceServers`, and a new `sessionOffer` to the same session) takes its place: the worker
drops its old client for the new one, and the game carries on. At most 3 reconnects in a row; a connection that stayed up
for 30 s earns them back. Then the client says the connection was lost.

**Leaving.** `stopSession(id)` ends the game, which saves first. A browser sends it as the page
goes away (`keepalive`).

## 4. The `input` channel: controller state

Binary, little-endian. Only the state of the controllers travels here, and the acks that time
it: a lost packet is replaced by the next, and nothing waits for a resend.

### Controller state, `0x10` (client → worker)

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | `0x10` |
| 1 | 4 | `seq`, u32 |
| 5 | 4 | `client_time_ms`, u32 |
| 9 | 1 | flags: bit 0 fast-forward, bit 1 rewind, bit 2 analog follows |
| 10 | 1 | `n`, ports, 1 to 4 |
| 11 | 2·n | buttons per port, u16: bit *i* is libretro's `RETRO_DEVICE_ID_JOYPAD_*` *i* |
| 11 + 2·n | 12·n | only with bit 2: per port six i16, left x, left y, right x, right y, L2, R2 |

- Every packet is the **whole** state: every port's buttons, the hotkeys and, with bit 2, every
  port's sticks. Without bit 2 the sticks are centred. Sticks run from −32768 to 32767, x to the
  right and y **down**; triggers from 0 to 32767. Apply a dead zone (0.15 of the range) before
  sending.
- Send on every change, and a heartbeat every 100 ms. Send each change of buttons or hotkeys
  (and sticks coming to rest) twice more, about 16 ms apart, with the same `seq`; a stick that
  merely moves may go once, as often as every 4 ms, its next movement replacing a lost one.
- `seq` goes up by one for each new state or heartbeat, wrapping. The worker applies a packet
  only if its `seq` is newer than the last it applied (newer: less than half the number space
  ahead). A new connection may start again from any number.
- The game reads the state once a frame. A button pressed in any state the worker takes reaches
  the next frame even if a later state lets it go first, so a press and its release that arrive
  together still act for one frame. A client sends every press it sees in at least one state.
- `client_time_ms` is a monotonic clock in milliseconds, modulo 2³²: the time of the input
  event that made the change when that is under 100 ms old, else the time of sending. The worker
  only echoes it.
- Held input lapses: buttons and sticks the client stops refreshing are let go after
  `SovEmu__Streaming__Input__LapseMilliseconds` (500 ms by default; 300 to 5000), fast-forward and
  rewind after 500 ms, and all of them when the channel closes. While the in-game menu is open,
  send no buttons held.

### Ack, `0x90` (worker → client)

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | `0x90` |
| 1 | 4 | `seq` acknowledged |
| 5 | 4 | `client_time_ms`, echoed |
| 9 | 4 | `frame`: the emulated frame that took it |

Once a frame, for the newest state that frame took (heartbeats too), sent just before that
frame's video. `now − client_time_ms` (modulo 2³²) is the input round trip up to emulation;
ignore samples of 10 s or more, and keep the last 60. The first frame the client shows after an
ack is the one showing that input: the time from the input to it is *button to frame*. `frame`
counts emulated frames: between two acks it rises by more than the frames shown while
fast-forwarding or running ahead. A client MAY ignore it.

## 5. The `control` channel: state that must arrive

Ordered and reliable. Each message is one UTF-8 **text** message holding one JSON object, at
most 16 KiB, with its kind in `type`. Keys a message does not need may be left out; unknown
types and keys are ignored.

### Client → worker

| `type` | When | Keys |
|---|---|---|
| `pause` | when it changes, and as the channel opens if the menu is open (a new connection starts unpaused) | `paused`: the in-game menu is open, so the game holds still. It stays paused until `false` comes or the channel closes. |
| `facts` | once known, and again if they change | `decoder` (the video decoder's name), `low_latency_decode`, `game_mode` (the TV's low-latency mode asked for), `wifi_lock` |
| `stats` | once a second while connected; skipped while the channel's `bufferedAmount` is above 0 | the client's view of the stream, below |

`stats` keys, every one optional. Times in ms, rates in kbit/s:

| Key | Meaning | The worker |
|---|---|---|
| `fps` | frames decoded per second | adapts the bitrate to it |
| `frames_dropped` | video frames dropped since the stream began | adapts to it |
| `decode_ms` | decode time per frame | adapts to it; prices codecs at the device's next start |
| `net_rtt_ms` | the selected candidate pair's round trip | paces keyframes and the link check by it |
| `packets_lost` | video and audio packets lost since the stream began; a negative count is read as 0 | logs it |
| `jitter_ms`, `kbps`, `width`, `height` | as received | logs them |
| `input_rtt_p50_ms`, `input_rtt_p95_ms`, `input_to_frame_ms`, `estimate_ms` | from the acks (section 4) and the client's estimate of button to pixel | logs them |

### Worker → client

| `type` | When | Keys |
|---|---|---|
| `link` | as the channel opens if the check has a result; a few times a second while it runs; once done; again if the connection moves | `state` (`probing`, then `done`), `elapsed_ms`, `budget_ms`, `path` (`lan`, `direct`, `relay-udp`, `relay-tcp`), `client_end` (`host`, `nat`, `relay`), `server_end` (`host`, `public`, `relay`), each empty while not known, `estimate_kbps`, `start_kbps`, `stopped_by` (`ceiling`, `steady`, `trouble`, `budget`, `unavailable`, `off`), `rtt_ms` |
| `pipeline` | when the stream starts, and when any of it changes | `renderer`, `renderer_software`, `video` (`codec`, `encoder`, `hardware`, `fallbacks`, `width`, `height`, `fps`, `kbps`, `limited_by`, `estimate_kbps`), `audio` (`codec`, `source_hz`, `kbps`), `run_ahead` |
| `loading` | from the connection check to the first picture: on each change of stage and every 250 ms, then once `playing` | `stage` (`checking`, `booting`, `continuing`, `playing`), `fraction`, `label`, `detail` (section 7) |
| `notice` | when the video bitrate the player is told of moves | `kind` (`slow_connection`, `device_behind`, `connection_improved`, `higher_quality`), `line` |
| `test_result` | the connection test only (section 9): once its check is done, and again if the connection moves | `level` (`good`, `limited`, `slow`), `line` |

Before a new client's picture starts, the worker checks its link: no video comes while `link`
is `probing`. How the player is connected is the worker's to say, from the pair ICE selected,
and it says it again whenever that pair moves (from the relay to a direct path, say): show
`link`'s, never one worked out from the client's own candidate statistics. `path` is the
summary (`lan`: the same network or the server's own machine; `direct`: from elsewhere,
straight to the server; `relay-udp`, `relay-tcp`: through the built-in relay, reached over UDP
or TCP). `client_end` is whose address the client's end is: its own (`host`), its router's as a
STUN server finds it (`nat`), or the relay's. `server_end` is the server's own (`host`), its
router's public address forwarded to it (`public`), or the relay's. A client does not send its
own `path` in `stats`; the worker ignores one that does.
`estimate_kbps` moves by itself without a new `pipeline`. Show a `notice`'s `line` for 5 s; its
`kind` picks the icon: a weak signal for `slow_connection`, a rising one for
`connection_improved`, a gauge for `device_behind` and `higher_quality`.

## 6. In the game

Each is a GraphQL mutation, the session's `id` given:

- `saveState(sessionId, slot)` (1 to 9, with a screenshot) and `loadState(sessionId, slot)`
  (0 is the auto save); the game's `saves` lists them.
- `resetSession(id)`; `setDisc(sessionId, disc)` (from 1) for a game of several discs.
- Cheats: `addCheat`, `setCheatEnabled` and `deleteCheat` apply to a running game at once.
- `setDisplayFilter(system, filter)`, drawn by the client ([DISPLAY_FILTERS.md](DISPLAY_FILTERS.md)),
  and the controller mappings ([CONTROLLERS.md](CONTROLLERS.md)).

## 7. The loading bar

One bar runs from the moment a game is begun to its first picture, worked out by the server so
every client shows the same: `fraction` (0 to 1 along the whole start), `label` (what is
happening) and `detail` (the megabytes read, the seconds waited, or why the start failed).
Before `READY` they come with each `StartStatus`; after the client connects, in `loading` on the
control channel. A client shows them as they come, keeps the bar from moving backwards, and
keeps its loading screen up until the first frame has arrived.

Each stage has a stretch of the bar. Where the stage can be measured (bytes read, the connection
check's time against its budget) the bar is exact; where it cannot, it eases on towards the
stretch's end without arriving.

| Stage | Bar | Label | Measured by |
|---|---|---|---|
| `STOPPING` | 0 → 0.08 | Saving your last game | |
| `LAUNCHING` | 0.08 → 0.12 | Starting the emulator | |
| `CORE` | 0.12 → 0.18 | Loading the emulator | |
| `PATCH` | 0.18 → 0.22 | Applying the patch | |
| `CONTENT` | 0.22 → 0.85 | Loading the game | bytes read, where the total is known |
| `READY` | 0.85 | Ready | |
| connecting (the client's) | 0.85 → 0.88 | Connecting, or Reconnecting | |
| `checking` | 0.85 → 0.97 | Checking your connection | the check's time against its budget |
| `booting` | 0.97 → 0.995 | Starting the game | |
| `continuing` | 0.97 → 0.995 | Loading your save | |
| `playing` | 1 | Playing | |

Between `READY` and the first `loading` only the client knows what happens: it is connecting.
It eases the bar from 0.85 towards 0.88 (most of the way in 3 s), saying "Connecting", or
"Reconnecting" when it replaces a connection; after 3 s, the seconds in `detail`. A client MAY add
a hint of its own to a long wait for the first picture (how to open its menu).

## 8. Timing

| What | Value |
|---|---|
| `startProgress` poll | 250 ms |
| ICE gathering before the offer | at most 1.5 s |
| Connect, disconnected grace, reconnects | 15 s, 5 s, 3 in a row; earned back after 30 s up |
| Controller heartbeat; resends of a change | 100 ms; 2, about 16 ms apart |
| Lapse of held input | 500 ms by default (300 to 5000); hotkeys 500 ms |
| `stats` | once a second |
| Input round trips kept | 60 |
| Idle timeout of a game no client is connected to | 300 s |

## 9. The connection test

A player can test their connection outside a game, over the path a game's stream takes. The test
connects as a game does and checks the link as a game's start does, with no game. Each client
offers it on a screen of its own, never from the player.

1. Ask for `iceServers` (the STUN servers and the relay, with this player's credentials), as for
   a game.
2. Make an offer as for a game: a receive-only video track (VP9, with its RTX), the `control`
   channel, and one more data channel of any other label for the echo. Gather as section 3 says.
3. `testConnection(sdp)` returns the answer. Any signed-in player may call it. It fails with
   `TOO_MANY_REQUESTS` when two tests already run on the server, when this player has one
   running, or when they have started five in ten minutes; show the error's message as it is.
4. Once connected, the worker pads the video toward the stream's ceiling (no frame is sent) and
   reports the check on `control` as `link`, as section 5 describes, for up to 10 s. When it is
   done, `link` comes with `state: done` and then `test_result`.
5. Send pings on the echo channel throughout (a sequence number and the send time, as text): the
   worker sends each back unchanged. Ten or more, sent 100 ms apart from the moment the channel
   opens, give the round trip (the median) and the jitter (the mean difference between
   consecutive round trips); a ping not back in 2 s is lost.
6. Close the connection when the result is shown. The worker leaves after 30 s in any case.

Show `test_result`'s `line` as it is, with an icon picked by `level` alone: a check for `good`, a
caution sign for `limited`, a warning for `slow`. The rows under it are worded as the stats
overlay's: the speed is `link.estimate_kbps` (as `18.2 Mbit/s`), and Network, TURN server,
Transport and Path come from `link` as in a game. A client that offers no video still gets the
echo and the path, and `stopped_by: unavailable` with no speed.
