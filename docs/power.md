# Redraws and power

Code: `src/main.rs` (`RedrawRequested`, `user_event`, `FrameRate`),
`src/ui/chrome.rs` (`frame`, `wake_tick`), `src/ui.rs` (`wake_by`, `take_wake`).

punkterm draws a frame only when something on screen changes, so a window
left open on a laptop costs next to nothing. Every frame redraws the whole
window, and each one also costs the compositor and X server, so the number of
frames is what matters.

## When a frame is drawn

| Cause | Rate |
|---|---|
| Session output, keys, mouse, resizes | As it comes, at most once per display refresh |
| Gliding motion: fades, the session-switch wipe, the rail indicator, the cursor spring, the ambient light shifting, subtitles decoding | Every display refresh, only until it settles |
| A Claude session working (its `RUN` spinner) | 12 a second; 4 with punkterm in the background |
| A Blocked tile breathing in the Ctrl+Shift+D grid | 30 a second |
| The HUD clock | Once a second |
| Window minimized or covered | None; sessions are still read (status, sounds) and the window redraws when it shows again |

`frame()` returns `animating` only for gliding motion, which needs every
refresh. Motion that steps instead, such as a spinner, calls `wake_by` with
the time of its next step, and the event loop waits until the earliest of
those and the clock's next second (`ControlFlow::WaitUntil`). A spinner can
turn at 12 frames a second without the window redrawing at 60.

Under a compositor, X11 seldom reports a window as covered (`Occluded`), so
when punkterm is unfocused it also asks whether the window is minimized.
Focusing the window, or the window showing again, resumes drawing.

Output from the sessions' reader threads wakes the event loop with one event
at a time: a burst of output is read in one go, not as an event per chunk.

punkterm asks wgpu for the low-power GPU, so on a laptop with two GPUs it
stays on the integrated one.

## Checking it

Run with `PUNKTERM_DEBUG=1` and punkterm prints the frames drawn per second
every 5 seconds:

```
PUNKTERM_DEBUG=1 punkterm -e "sleep 600"     # ~1 frame/s: the clock
```

A session showing Claude's working footer should read about 13 frames a second
when focused and 5 in the background. Anything at the display's rate with
nothing moving is a frame loop that never settles.
