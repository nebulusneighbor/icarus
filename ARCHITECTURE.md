# Architecture

```
 Claude / any agent   TouchOSC / VR   native app, browser GUI, WebXR   scripts
        │ MCP              │ OSC          │ WebSocket       │ JSON socket   │
        └──────────────────┴──────────────┴───────┬─────────┴───────────────┘
                 requests ▲ │ events (subscribed path prefixes)
                          │ ▼
                       icarus-session   (one per running project)
          transactions · gestures · undo/redo with attribution · path tree · feeds
                 │                                   │
        EngineSink (live)                    queries: render, probe
                 ▼                                   ▼
   icarus-pipewire ◄─ icarus-engine ─►  icarus-render ─► icarus-analysis
   (realtime thread)   (graph, devices)  (forked, offline, parallel)
```

## Rules

These hold for every change. If one has to bend, discuss it in an issue first.

1. **One door.** All changes go through `Session::handle(client, Request)`. Adapters translate; they never mutate the project themselves. If a client needs a capability, add it to the protocol so that every client gets it.
2. **Everything addressable and observable.** New state gets a path in `icarus-session/src/paths.rs`, readable and (where it makes sense) writable, with `list` support so clients can discover it. Add it to `flatten` in `events.rs` too, and every change to it is broadcast automatically.
3. **Every write is a command.** Writes are validated, undoable and attributed to a client. Transactions are all or nothing.
4. **Determinism.** Engine output depends only on the project. No wall-clock time, no unseeded randomness, no `std` hashing in DSP, no block-size-dependent maths. Parameters are resolved per frame from the absolute sample position. The render tests must stay green.
5. **The audio thread never waits.** No locks, allocation or freeing on it. Graphs are compiled off-thread and swapped through a ring buffer, and old graphs are sent back to be freed.
6. **Self-describing.** Every parameter carries a `ParamSpec`: range, curve, unit, a semantic tag, and a description of what it does to the sound. Agents read these, so write them for a musician.
7. **Agents are clients, not components.** Icarus ships no AI. Any agent attaches through an adapter, several can attach at once, and none gets special powers.

## Extending

| You want to add | Where |
|---|---|
| A device | `icarus-engine/src/devices/`: implement `Processor`, give it a `PARAMS` table, register it in `DEVICES` and `create`. It must be deterministic. |
| An audio feature | `icarus-analysis`: add a field to `Features` and to `NAMES`/`values()`; probes rank it automatically. |
| A command | `icarus-model` `Command`, then `icarus-session/src/apply.rs`, then a path in `paths.rs` if it is state. |
| A transport (gRPC, MIDI, ...) | A module in `crates/icarus/src/` that turns its input into `Request`s, like `socket.rs`. Use a client name such as `grpc:<peer>`. Open a feed per connection with `Session::open_feed`, pass it to `handle_with_feed`, deliver its events, and close it when the connection ends. |
| An agent | No code needed: connect over MCP, OSC or the socket. If your agent needs something it can't do, that's a missing protocol feature, so open an issue. |

## The GUIs

There are two, and both are ordinary clients that read the same `/ui` document. Agents connect to the session, never to a GUI, so agent access is identical whichever GUI is open, and both can be open at once.

**The native app** (`crates/icarus-app`, egui) talks to the session through `icarus-client`: `Local` when it hosts the session (plain `icarus`, which also serves the browser GUI and the agent socket), and `Remote` with `--connect`. A background thread receives events and wakes the UI only when something changed. The app patches parameters, touches and transport in place, and reloads the snapshot for anything structural. Panels in `src/panels/` mirror the browser panels of the same type. Its tests (`src/tests.rs`) drive the real app headlessly with `egui_kittest` against a real session while an "agent" works the same session, and save screenshots to `target/app-*.png`. They also enforce accessible names on every input and fail on glyphs no installed font can draw.

**`controls` panels** are the declarative middle ground: `props.widgets` lists knobs, faders, XY pads, labels, buttons (with any protocol request), rows and columns. Both GUIs render them natively, so an agent can build a panel for either GUI without writing code.

### The browser GUI

The browser GUI (`crates/icarus/gui/`) is plain ES modules with no build step, served on the WebSocket port. It follows the rules above like any client: it loads a snapshot, subscribes to `/`, and sends ordinary requests. Knob and fader drags are gestures, so a person's hand shows in `/touches` just like an agent's.

Everything that shapes the GUI is data in `/ui` (see the README). `app.js` rebuilds the layout whenever `/ui`, the graph or the project changes. Parameter and touch changes only refresh the affected controls in place, so drags stay smooth.

- **Tracks are an interpretation, not an engine concept.** `/ui/tracks` names chains of nodes. Track operations in `tracks.js` change the graph and `/ui/tracks` in one transaction. The Graph view shows the real thing, including nodes no track claims.
- **Custom panels** (`/ui/components/<type>/source`) run in `<iframe sandbox="allow-scripts">`, talking to the page only by `postMessage`. They get the same powers as any protocol client, attributed to `<gui client>/<panel id>`. A component with the same name as a built-in replaces it.
- **Adding a built-in panel:** write `gui/panels/<name>.js` exporting `(el, ctx, panel, id) => ({update?, destroy?})`, register it in `BUILTINS` in `app.js` and in `FILES` in `src/gui.rs`.

`node scripts/gui-smoke.mjs` drives the GUI in headless Chromium while an agent works the same session over the socket, and checks that each sees the other. CI runs it.

## Gestures

A gesture is `begin → move* → end` on one parameter, held by one client. While it's held, other clients can't move that parameter (like a finger on a motorised fader). The whole gesture is one undo step. With `record: true`, moves carrying `at_s` are written to automation. Live playback hears every move immediately, because parameter-only changes go straight to the audio thread without recompiling.

## Events

Every change is an `Event { seq, client, label, changes: [{path, value, normalized?}] }`. Transactions, undo, redo and load are diffed: the project is flattened into leaf paths before and after, and every leaf that differs becomes a change (`null` when removed). Gestures skip the diff and emit exactly what moved, so 60 Hz VR input stays cheap. Presence lives at `/touches/<node>/<param>`.

A feed is subscribed to path prefixes (`/` for everything). A change matches a prefix on whole segments, so `/nodes/f` doesn't match `/nodes/filt`. Feeds whose receiver has gone are dropped at the next event. `seq` is global, so a client that sees a gap knows it missed something and should re-read with `get`.

## Probing

`probe` clones the project once per combination of swept values, removes automation on the swept parameters in each fork, renders the forks in parallel, and measures a chosen node (any tap, not only the master). It returns every row, plus a sensitivity table: the least-squares change in each feature across each parameter's normalized range, strongest first. Because the engine is deterministic, a probe row equals a direct render of the same settings, and a test checks this.

## Clips

Clips are project data (`Project.clips`), so they are commands, undoable and attributed like everything else. The engine compiles each instrument node's clips into a note stream (`icarus-engine/src/seq.rs`): Arrangement notes are a pure function of the absolute sample position, like automation, so renders stay deterministic and include them. Session launches are live state, like the transport: the session keeps a `Launch` per node on the transport clock (samples since play started, which never loops), quantized to the next bar, and sends it to the audio thread without recompiling. The live output re-applies launch states to every recompiled graph, so a structural edit doesn't lose its place. Offline renders ignore Session launches.

## Known limits (prototype)

- Instruments are monophonic: in overlapping notes, the latest one wins.
- Session clips are heard live but not rendered offline; put a part in the Arrangement to render or probe it.

- Structural edits recompile the graph and reset DSP state, so you may hear a click.
- The session is behind one mutex, so a long probe blocks other clients until it finishes.
- Event queues are unbounded: a subscriber that never reads (for example an MCP agent that never calls `events`) grows its queue.
- The WebSocket, socket and OSC adapters have no authentication. Bind them to localhost unless the network is trusted. This matters more now: anyone who can connect can also install custom panel code. It runs sandboxed, but it can still do anything a client can.
- Every structural change rebuilds the whole GUI, and custom panels reload on any `/ui` change.
- A transaction that changes nothing returns `"unchanged": true` and is not added to history.
- Offline renders always start at sample 0 so that the state at the start of the region is correct, which means rendering late regions costs more.
- Devices are compiled in. Plugin hosting and hot-loaded devices are on the roadmap.
