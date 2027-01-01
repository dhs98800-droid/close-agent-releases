# Per-frame statistics summary (1.1.6 verification report)

Environment: CLOSE_CODE_DATA_DIR=/tmp/x/data CLOSE_CODE_HOME=/tmp/x/home CLOSE_GUI_PORT=8790 (isolated instance)
Model: bigmodel glm-5.3 (real key, real streaming turn)
Collection: rAF per frame + element-level scrollTop setter (records the function name + line number of `new Error().stack`)

## Scenario a: real model turn

### Baseline 1.1.5 (1 long turn, 65583 frames)

- scrollTop writes: 63415, from 5 **independent write points**:
  streamFollowStep easing 62766 / springCollapseHeight pin-bottom 456 / smooth eased 162 / instant jumps 16+15
- Per-frame > 4px: 133 (max 97.5px); non-monotonic 112; negative displacement within 220ms after a positive one 110
- finalGap=2px and the easing loop never exits (1/64px rounding)

### After the fix (30 automated rounds, 90362 frames + the reviewer's independent 6 rounds, 13983 frames)

| Metric | Our 30 rounds | Reviewer's 6 rounds |
| --- | --- | --- |
| Frames | 90362 | 13983 |
| Writes | 78985 | 13927 |
| Writers | 1 family (2-4 line numbers per round: 2501/2527/2540/2549), 0 outside the family | same as left, 0 outside the family |
| True jitter (negative displacement >> same-frame shrink) | 0 | 0 (the 6 frame exceptions are all same-frame shrink-then-grow or 1px quantization) |
| Max single-frame displacement | 477px (initial catch-up after sending in a multi-screen session, same semantics as 1.1.5) | 22px (short turn) |
| finalGap | <= 2.5px (see below after the turn-end path fix) | before the fix 4/10 stopped at 272-294px; after the fix 0 cases |

Note: the claim "number of writer line numbers = 1" is inaccurate -- by family it is 1, by line number it is 2-4. All line numbers are inside
scrollScrubStep / scrollScrubPin.

## Scenario b: typing (30 rounds of synthetic input events, single line -> three lines, character by character)

For both 1.1.5 and 1.1.6: 0 writes, 0 non-monotonic, 0 big jumps (scrollTop is constantly 0 when the conversation area does not overflow).
IME composition events were not injected; "it jumps on every character typed" could not be reproduced in this environment and is not claimed fixed (unverified).

## Scenario c: user scrolls up when the reply ends

1.1.6 verified with a real tool turn: after scrolling up midway autoScroll=false, and during detached the app wrote 0 times
(including 0 pin writes), and the position stays put. The 30 automated rounds did not include this scenario (manual scroll-up); this item rests on a single manual measurement.

## Appendix: 30-round details

See `docs/scroll_runs_30.json`.

## finalGap at turn end (assistant_done)

The second review round found: 4/10 real turns stopped at 272-294px at the end with autoScroll=false. The root cause is
that after `appendAssistantFlush()` it synchronously uses `nearBottom()` to judge "whether the user scrolled up" -- flush only scheduled rAF,
so what was read was still the old scrollTop. Fix: record `wasFollowing` before flush, and detach only when `!wasFollowing`.

Deterministic A/B (constructing 2520 chars of an unrendered batch, then synchronously triggering assistant_done):

| State | gap after 1.5s | autoScroll |
| --- | --- | --- |
| Before the fix | 1067px | false |
| After the fix | **3px** | **true** |

End-to-end (local SSE, one 3480-char final segment): after the end, 8 samples all have gap = 3px. Real scroll-up case: displacement 0px.
