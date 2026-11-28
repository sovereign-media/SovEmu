# Commands

How the numbers in [`../button-to-photon-firetv-2026-11.md`](../button-to-photon-firetv-2026-11.md)
were taken, so they can be taken again. The clips themselves are not committed (they are film of a
room); the per-press readings are in [`presses.csv`](presses.csv).

## The game's own lag

The suite on snes9x with no server. The holds open **Test Patterns → Color & Black → White & RGB
Screen**, then press R four times; `--run-ahead` is 0, 1 and 2 in turn.

```bash
sovemu-worker headless --core cores/snes9x_libretro.dylib --rom "data/roms/snes/240p Test Suite.sfc" \
  --frames 1000 --png-every 1 --run-ahead 0 \
  --hold 400-405:a --hold 480-485:a \
  --hold 520-524:down --hold 532-536:down --hold 544-548:down --hold 556-560:down \
  --hold 568-572:down --hold 580-584:down --hold 592-596:down --hold 620-625:a \
  --hold 800-801:r --hold 851-852:r --hold 903-904:r --hold 957-958:r --out lag
```

For each press at frame N, the lag is the number of frames from N to the first `frame_*.png` whose
bytes differ from frame N−1 (`md5 -q`).

## The server

Built from `main` (`f6bb737`), with the web client from `scripts/fetch-web.sh bleeding`, on the
same LAN as the Fire TV Stick. One run per setting:

```bash
SovEmu__Streaming__AdvertiseAddress=<this host's LAN address> \
SovEmu__Systems__snes__RunAhead=0 \
target/release/sovemu-server --data-dir <fresh dir> --roms-dir ../data/roms \
  --cores-dir ../cores --web-dir ../.web --http 0.0.0.0:8080
```

and again with `SovEmu__Systems__snes__RunAhead=1`.

## The clips

A Pixel 11 in slow motion at 1/8 (240 fps capture), side-on to the controller's bumper with the
TV behind it, pulled from the phone unchanged:

```bash
adb pull /sdcard/DCIM/Camera/<clip>.mp4 .
ffprobe -v error -select_streams v:0 \
  -show_entries stream=nb_frames:stream_tags=com.android.capture.fps -of default=nw=1 <clip>.mp4
```

The Pixel stores a 240 fps capture with `r_frame_rate=30000/1001` and
`com.android.capture.fps=240`: every frame is kept, timed for playback at about 30 fps. Real time
is the playback timestamp ÷ 8. Some clips drop 8 frames at a time every 0.6–0.8 s; the timestamps
carry the gap, so intervals are taken from timestamps, never from frame counts:

```bash
ffprobe -v error -select_streams v:0 -show_entries packet=pts_time -of csv=p=0 <clip>.mp4 \
  | sort -n | awk 'NR>1 && $1-p>0.1 {g++} {p=$1} END {print "gaps:", g+0}'
```

## Finding the screen changes

The mean colour of a patch of the TV that the hand never crosses, for every frame (the crop is the
patch's position in that clip, in the rotated 1080×1920 frame):

```bash
ffmpeg -nostdin -v error -i <clip>.mp4 -vf "crop=W:H:X:Y,signalstats,metadata=print:file=-" -f null -
```

A change is where the patch's Y/U/V distance from 6 frames before exceeds 20 and has settled 8
frames later. Its frame is the first one that differs by more than 10 from the frame 3 before: the
first light of the new colour.

## Finding the presses

Read by eye. For each change, the frames from 76 to 40 frames before it (every third frame,
cropped around the controller's top edge) are tiled side by side; the touch is the first tile in
which the fingertip is on the bumper. Presses where the finger was already resting on the bumper at
the start of the strip are left out: their click isn't visible.

```bash
ffmpeg -nostdin -v error -ss <timestamp of change−76> -i <clip>.mp4 -frames:v 37 \
  -vf "select='not(mod(n\,3))',crop=340:280:X:Y,scale=150:124,tile=13x1" \
  -fps_mode passthrough -frames:v 1 strip.png
```

An automatic touch detector (fingertip skin colour against the controller's top edge) was tried
and dropped: the screen colours, red above all, read as skin.
