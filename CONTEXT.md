# Klipt

A lightweight, fast desktop tool (Windows) for trimming game clips (primarily
NVIDIA ShadowPlay recordings) down to a single short moment, without re-encoding. Built
to replace heavyweight editors (ClipChamp) and to be friendlier than LosslessCut.

## Language

**Clip**:
A source video recording opened for trimming — typically a multi-minute ShadowPlay
capture. The unedited input, never the result.
_Avoid_: Video, recording, footage (when precision matters)

**Region**:
The single contiguous range of a Clip the user wants to keep, defined by an in-point
and an out-point. Exactly one Region per Clip — there is no multi-segment selection.
_Avoid_: Segment, selection, range, cut

**In-point / Out-point**:
The start and end boundaries of the Region, set by sweeping a drag across the
Timeline (drag-select) or by dragging the in/out handles individually.
Lossless Trim can start at a keyframe before the in-point.
_Avoid_: Mark in/out, start/end time

**Timeline**:
The scrubbable strip beneath the video showing the full Clip duration, the playhead,
and the draggable in/out handles bounding the Region.

**Trim**:
The act of producing an output file containing only the Region, by stream-copying
(no re-encode) from the Clip.
_Avoid_: Export, render, cut, save (as verbs for this action)

**Watched folder**:
The folder Klipt monitors for Clips. It defaults to the system Videos folder
when available. Klipt also monitors a configured output folder.

**Media kind**:
The classification the library gives every listed file — `video` (opens the trim
editor), `anim` (GIF/WebP, opens the Viewer), or `audio` (opens the editor in
audio-only mode). Exports in a folder Klipt scans can appear in the library.
_Avoid_: file type, format (when meaning this three-way split)

**Viewer**:
The overlay that opens for `anim` media — the webview animates the file natively —
with the card file actions (Copy / Reveal / Rename / Delete). Distinct from the
editor: nothing is trimmed in the Viewer.

## Flagged ambiguities

- **"Single region"** caused confusion during design: dragging one in-handle and one
  out-handle *is* one contiguous Region. "Multi-segment" (selecting several
  disconnected chunks from one Clip) was explicitly rejected for v1.

## Example dialogue

> **Dev:** When the user drags the out-point past a keyframe, does the Region update live?
> **User:** The handle moves freely. Trim may include a little extra footage
> before the in-point so it can copy the encoded video.
> **Dev:** And there's only ever one Region per Clip?
> **User:** Right. One funny moment per recording. If they want two, that's two Trims.
