# SlimRDM

Tauri 2 (Rust) + React 18 / TypeScript SSH/RDP connection manager.

## Dev
```bash
npm run tauri dev
```

## Repo
https://github.com/GnomishGames/slimRDM

## Gotchas

**No React StrictMode** — double-effect behaviour opened SSH connections twice. Do not re-add it.

**NewConnection / NewGroup structs** — Rust backend uses separate input types with no `id`/`created_at`. IDs are generated server-side. Do not send `id` from the frontend when creating.

**Tauri v2 capabilities** — all frontend permissions must be in `src-tauri/capabilities/default.json`. Silent failures → check there first.

**xterm.js live theme updates** — use `useSettingsStore.subscribe()` (imperative, not a React effect). After setting `term.options.theme`, call `term.refresh(0, term.rows - 1)` to force canvas repaint on idle terminals.

**SSH EOF → tab close** — Rust SSH loop uses `tokio::select!` on disconnect channel + `channel_eof` handler. This is what makes `exit` in the shell close the tab.

**Sidebar ordering** — every list the sidebar renders (categories, groups, connections, tunnels) is ordered in `src/utils/ordering.ts` and nowhere else. The Rust `list_*` commands and the appStore mutations deliberately do **not** sort; adding a sort back to either reintroduces the bug where order depended on which code path last touched the array.

**RDP modifier keys** — WebKitGTK with an ibus IM context never delivers a `keydown` for a bare modifier key (only the keyup), so remote modifier state is reconciled from each event's `ctrlKey`/`altKey`/`shiftKey`/`metaKey` flags in `src/utils/rdpKeyboard.ts` — **not** from modifier key events. Driving it from modifier keydowns is the obvious-looking approach and silently reintroduces the bug where Ctrl+C typed a literal "c". Two rules the platform forces: a modifier's own event uses the event type rather than the flag (the Control keyup reports `ctrlKey: true`), and a key release never synthesizes a modifier press.

**RDP remote cursor** — the session runs with `pointer_software_rendering: false`, so the server never paints the cursor into the framebuffer; it ships pointer bitmaps out of band. `ActiveStageOutput::PointerBitmap`/`PointerDefault`/`PointerHidden` must be forwarded to the frontend (`rdp-cursor`) and turned into a CSS cursor on the canvas — planning logic in `src/utils/rdpCursor.ts`. Drop them and every remote shape (resize arrows, I-beam, busy ring) silently disappears, leaving the local arrow. Within one output batch only the **last** pointer state is applied: a cached-pointer change emits `PointerHidden` immediately followed by `PointerBitmap`, and honouring both blinks the cursor off between shapes.

**Legacy TLS fallback** — some Windows hosts offer only CBC cipher suites and a
SHA-1 signed RDP certificate, which rustls cannot negotiate at all, so the server
resets the socket mid-handshake (`TLS upgrade failed: Connection reset by peer`).
A refused handshake is retried once over OpenSSL in `src-tauri/src/commands/legacy_tls.rs`.
`set_security_level(0)` is load-bearing for a non-obvious reason: it is what makes
OpenSSL advertise `rsa_pkcs1_sha1`, without which a server whose only certificate
is SHA-1 signed has nothing it can present. CBC suites themselves are fine at
level 2, so "we only need old ciphers" is the wrong mental model. The cipher list
deliberately excludes the broken families — forcing this path costs an attacker
only a TCP reset.

**Graphics pipeline (EGFX)** — hosts running the WDDM RDP display driver paint
*only* through `Microsoft::Windows::RDS::Graphics`. They still advertise the
legacy bitmap codecs but never produce them, so a client without the channel gets
a healthy, logged-on session (clipboard and all) on a permanently blank canvas.
The connector advertises it only with `support_dyn_vc_gfx_protocol: true` in the
`Config` in `commands/rdp.rs`, and its default is off. `commands/egfx.rs` decodes and queues
operations; every framebuffer write lives in `commands/rdp.rs` (`blit`, and the
op loop in `run_session`), in a framebuffer of its own because `DecodedImage`
exposes no mutable data. Clipping there is per row against the surface width —
tiles are always 64 wide, so the right-hand column overhangs any desktop whose
width is not a multiple of 64, and checking against the buffer length instead
wraps those pixels onto the next row.

**russh upgrades** — `vendor/russh` is upstream plus two login fixes marked
`PATCH (slimRDM)` in `src/client/encrypted.rs`; carry them over. Three things compile
fine and break users anyway, so keep their tests in `commands/ssh.rs`: known-host
fingerprints are stored without the `SHA256:` prefix, and a format change refuses every
known server as a changed key; the session loop must keep reading `channel.wait()`, even
while it is sending, or the session freezes after about 2 MB; and algorithm lists are
spelled out because russh drops old ones from its defaults. russh and ironrdp pin the same pre-release crypto crates, so
they usually have to be upgraded together.

**Server Deactivate All** — sent when a client reconnects to an existing session.
Until the client reruns the capability exchange the server sends no graphics,
which looks exactly like the EGFX blank screen. `ActiveStageOutput::DeactivateAll`
must never fall into a catch-all arm.

**Session restore** — `startSessionPersistence()` overwrites the saved snapshot, so
it must not run until the previous one has been restored or discarded. A pane closed
by its connection ending must call `markRemoteClose` before `closePane`: a graceful
reboot kills shells before it kills the app, and without the resulting save delay
those closes empty the snapshot just before it is needed. Panels mount on first view,
not on session creation, because connecting while hidden sends the remote a zero size.

**Claude resume** — `commands/claude_panes.rs` matches each local shell to a Claude
conversation through `~/.claude/sessions/<pid>.json`, which is internal to Claude Code
and may change; any failure must fall back to a plain shell. A vanished Claude is only
forgotten after 30s, because a shutdown kills it before it kills us. Staleness is
measured from the last use of any tab, not from now — comparing with the clock would
discard the whole workspace after a week away.

**Tailscale sync** — `commands/tailscale.rs` reads `tailscale status --json`. The backend
owns `Connection.tailscale`; `update_connection` ignores what the frontend sends for it.
A synced group follows one network (`Group.tailscale_network`) and ignores all others:
without that, signing in elsewhere fills it with that network's devices and hands them the
group's login. Match a link on network *and* node ID, because Headscale numbers nodes
1, 2, 3…, so IDs repeat. Headscale also has no network ID, hence the fallback to the suffix.
A device is removed only when the client is running and lists at least one peer: one that
is still starting otherwise looks like every device was deleted. Deleting or moving a synced
connection must go through `ignore_device`, or the next sync puts it back.

**Terminal copy and paste** — `src/utils/terminalClipboard.ts` owns all of it, and
`src/utils/forceSelectionMouse.ts` keeps the selection alive long enough to copy. Test
with Copy on Select **off**: a saved setting beats the default, and it hides every other
way copying can be broken. xterm drops the selection on each mouse report it sends and
each mouse mode it is told to set, even one already on; Claude Code, Codex and OpenCode
report all movement, and Claude Code and OpenCode repeat their modes when input follows
a pause. Ctrl+V must not simply paste: at a local PowerShell prompt several lines would
run as they arrive, so those go to PSReadLine as `^V`. Never answer an OSC 52 read (`?`),
which would hand the clipboard to a remote host.

**Credential storage** — passwords go in OS keyring under `host:port:username`, not in `slimrdm.json`. Connection record stores a `credentialRef` string. Changing the library or its version must keep the
names existing entries are stored under, or every saved password looks missing:
`<ref>.slimrdm` on Windows, and `service`/`username`/`target=default` in the default
collection on Linux. keyring 3 needs its platform features (`windows-native`,
`apple-native`); without them it compiles and silently keeps passwords in memory only.
