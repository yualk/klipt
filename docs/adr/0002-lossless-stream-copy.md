# Lossless stream-copy as the default trim

Klipt trims by copying encoded packets rather than re-encoding. Compatible MP4s
use linked libav; other inputs use the bundled FFmpeg `-c copy` path. Both retain
the original quality and avoid the cost of an encode.

The accepted cost: cuts can only land on **keyframes** (every ~1–5s), so in/out points
snap to the nearest keyframe instead of an exact frame. For trimming a clip down to "the
funny moment," ~1s of slack at the boundaries is fine. A frame-accurate re-encode
("precise mode") is a deliberate future option, not the default.

Audio: copy all tracks by default (ShadowPlay may record game + mic as separate streams);
a track selector is deferred until a real need appears.
