# Lossless stream-copy as the default trim

Klipt trims by copying encoded packets rather than re-encoding. Compatible MP4s
use linked libav; other inputs use the bundled FFmpeg `-c copy` path. Both retain
the original quality and avoid the cost of an encode.

The trade-off is frame precision. If the in-point falls between keyframes,
Trim can start at an earlier keyframe. The out-point limits the copied
duration; the two endpoints do not snap to the nearest keyframes. For one
moment from a recording, a short lead-in is preferable to re-encoding by default.

Audio: copy all tracks by default (ShadowPlay may record game + mic as separate streams);
a track selector is deferred until a real need appears.
