# Architecture

| Module | Responsibility |
|---|---|
| `lib` | `Options`, `Report`, traversal, cutoffs and boundaries |
| `decode` | Routes packets to `wrpl` decoders and keeps their context across parts |
| `world` | Rules for episodes, bindings, associations, lifecycle, tracks and damage comparison |
| `state` | Public state, event, motion and diagnostic types |
| `timeline` | Gameplay entries, repeats and statistic changes |
| `stats` | Player statistics and final results |
| `error` | `RecordingError`, a parser error with its place in the recording |

`wrpl` owns the wire format. This crate selects the messages and fields it applies and keeps the decoder context that the parser leaves to its caller. That context is the ECS template registry, the message class table of each part and the ground motion histories.

One pass feeds everything. Packets go through `decode` in chronological order. `world` applies each observation and emits events, track points and timeline entries. Enabling the timeline changes no other output.

## Invariants

- An entity is identified by its full ECS ID and creation packet.
- A reference resolves at its own packet and is never resolved again later. The only exception is a pending player reference, which binds to the first creation of exactly its ID.
- Output does not depend on the order in which parts are supplied.
- A capped list is a complete prefix. What follows is counted.
- No identity crosses a missing part. Of the decoder context, only ECS templates from before it are still used.
- The timeline never makes a reconstruction fail.

The tests share `tests/support`, which builds synthetic recordings. The `demo_recording` example uses it as well.
