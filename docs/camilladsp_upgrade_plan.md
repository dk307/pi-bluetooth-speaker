# CamillaDSP Upgrade Plan

**Purpose:** Reusable playbook for upgrading the DSP engine on this appliance — both the
`camilladsp` binary installed on the Pi and the `camilladsp-schema` crate our Rust services
compile against. Every future DSP upgrade follows §3 and records its per-change audit in the
§4/§5 format.

**Target hardware:** Raspberry Pi 4 Model B (Cortex-A72, `aarch64-unknown-linux-gnu`,
Debian 13 Trixie / glibc 2.41), cross-compiled with `-C target-cpu=cortex-a72`.

**Current pin (in tree):** `v5.0.0-beta.3` — `49ffe5be49fa49e1506fc081abeb7537e7a8169d`.
Audit record in §5; binary deployed to the Pi 4 and statically validated 2026-12-08 (§5.4),
listening checks still pending.

**Related:** [`camilladsp_5_upgrade.md`](camilladsp_5_upgrade.md) (the original beta.2 upgrade
and dynamic sample-rate pipeline — historical, do not rewrite),
[`amp_event_driven_hifiberry_plan.md`](amp_event_driven_hifiberry_plan.md) (`rate_watch` /
`dsp_watch` design).

---

## 1. Upgrade surface

| Component | Pinned where | Consumed by |
|---|---|---|
| `camilladsp` binary | `scripts/build_camilladsp_pi.sh`: `CAMILLADSP_TAG`, `CAMILLADSP_REV`, `BUILD_DIR` | `camilladsp.service` → `/usr/local/bin/camilladsp -w -p 1234 -o /var/log/camilladsp/… /etc/camilladsp/crossover.yml` |
| `camilladsp-schema` crate | workspace `Cargo.toml` (`rev = …`) → `Cargo.lock` | `crates/dsp`, `services/audio-manager` directly; `screen-manager`, `speaker-diagnostics` via `speaker-dsp` |
| WS client & telemetry | `crates/dsp/src/client.rs`, `crates/dsp/src/visualizer.rs` | `dsp_watch` (`SubscribeState` push), visualizer (`SubscribeSpectrum`), `dsp-info` diagnostics |
| Config validation | `services/audio-manager/src/rate_watch.rs` (`parse_config` / `validate_config` / `SetConfigJson`) | dynamic sample-rate switching |
| Live config | `baseline/etc/camilladsp/crossover.yml` | validated by the schema crate *and* by the binary on-device before the swap |
| Version mentions | `README.md`, `baseline/README.md`, `docs/audio_sources_plan.md`, `docs/visualizer_architecture_plan.md`, `CHANGELOG.md` `[Unreleased]` | docs only |

Protocol surface we exercise: `GetVersion`, `GetConfigTitle/FilePath/Json`, `GetState` /
`SubscribeState`, `GetProcessingLoad`, `GetRateAdjust`, `GetBufferLevel`, `GetClippedSamples`,
`GetStopReason`, `GetSignalLevels` + `Get{Capture,Playback}Signal{Peak,Rms}`, `GetVolume`,
`GetMute`, `SetConfig` / `SetConfigJson`, `SubscribeSpectrum`, `StopSubscription`,
`ResetClippedSamples`.

We **never** send fader/volume/mute commands to CamillaDSP: volume and mute are owned by the
MA12070P amplifier over I2C (`audio-manager`), and `crossover.yml` is a bare stereo passthrough
with no faders, mixers or filters.

## 2. Reading the changelog

1. **Beta → beta delta:** the GitHub release notes for the new tag —
   `https://github.com/HEnquist/camilladsp/releases/tag/<tag>`
   (API: `/repos/HEnquist/camilladsp/releases`). Beta releases carry a "What's Changed" list
   plus a `Full Changelog: compare/<old>...<new>` link.
2. **Cumulative 5.x summary:** `CHANGELOG.md` on branch **`next5`** (the 5.x development branch)
   — the `# 5.0.0` section, with full detail and measurements in `CHANGELOG_5.0_details.md`.
   ⚠️ The `master` branch changelog stops at `4.1.3`; reading it silently hides everything about
   5.0.
3. **Protocol conformance artifact:** `docs/websocket_schema.json` in the new tag (present from
   beta.3 on) — JSON Schema of every websocket message; every object denies unknown properties.
4. Turn the release notes into the per-change audit table (§4) **before** touching code.

## 3. Upgrade procedure

### 3.1 Resolve and verify the tag (zero-trust)

```bash
git ls-remote https://github.com/HEnquist/camilladsp.git refs/tags/<new-tag> refs/tags/<old-tag>
```

Record both SHAs. The tag commit is what we pin (`rev =` in `Cargo.toml`, `CAMILLADSP_REV` in
the build script).

### 3.2 Diff the schema crate between the two revs

Cargo keeps both checkouts once the new rev has been fetched:

```bash
OLD=~/.cargo/git/checkouts/camilladsp-*/<old-sha-short>
NEW=~/.cargo/git/checkouts/camilladsp-*/<new-sha-short>
diff -rq "$OLD/camilladsp-schema" "$NEW/camilladsp-schema"
diff -u "$OLD/camilladsp-schema/src/protocol.rs"    "$NEW/camilladsp-schema/src/protocol.rs"
diff -u "$OLD/camilladsp-schema/src/config/mod.rs"  "$NEW/camilladsp-schema/src/config/mod.rs"
diff -u "$OLD/camilladsp-schema/src/config/utils.rs" "$NEW/camilladsp-schema/src/config/utils.rs"
```

`protocol.rs` = wire format / command shapes. `config/*` = validation rules and *defaults*
that both `rate_watch` and the binary apply — silent behavior changes hide there (see §5.2).

### 3.3 Bump every pin

- `Cargo.toml` — `camilladsp-schema` `rev` (+ its version comment)
- `scripts/build_camilladsp_pi.sh` — `CAMILLADSP_TAG`, `CAMILLADSP_REV`, both header comments,
  **and the `BUILD_DIR` default** (the script hard-fails on a stale checkout with
  `Unexpected revision … expected …`; bumping the suffix, e.g. `/tmp/camilladsp-5b3` →
  `/tmp/camilladsp-5b4`, forces a clean clone)
- `crates/dsp/tests/dsp_integration.rs` — `GetVersion` mock value + assertion
- Version mentions: `README.md`, `baseline/README.md`, `docs/audio_sources_plan.md`,
  `docs/visualizer_architecture_plan.md`, and this file's "Current pin" line
- `CHANGELOG.md` under `[Unreleased]`
- `Cargo.lock` — regenerated by the next `cargo` invocation after the `rev` bump

Do **not** rewrite `docs/camilladsp_5_upgrade.md` or already-released `CHANGELOG` entries —
they are historical records.

### 3.4 Compile probe and fix call sites

```bash
cargo check -p speaker-dsp -p audio-manager -p speaker-diagnostics --all-targets
cargo check --workspace --all-targets
cargo test  -p speaker-dsp -p audio-manager
```

Breakage from protocol-type changes is usually mechanical (the beta.3 case: 24 unit-variant
call sites, §5.2). Keep `crates/dsp/tests/ws_wire_format.rs` green: it proves command
serialization stays byte-compatible with the previous schema, i.e. a new client still talks to
the old binary across a rolling upgrade.

### 3.5 Cross-compile, validate and install the binary

```bash
scripts/build_camilladsp_pi.sh --build-only   # cross-compile + glibc symbol gate
scripts/build_camilladsp_pi.sh                # validate config on the Pi, swap binary, restart
```

Invariants the script enforces — re-verify them each upgrade, they can bit-rot:

- the `sed` anchor `#[macro_use]` still exists in upstream `src/bin.rs` (carrier for the
  `log10f@GLIBC_2.17` symver directive, mirrored from `crates/common/src/glibc.rs`)
- `objdump -T` gate: no `GLIBC_2.42+` symbols in the artifact
- on-device: `camilladsp --version` and `camilladsp -c /etc/camilladsp/crossover.yml` must
  succeed **before** the running binary is replaced; the restart lives in an `EXIT` trap

### 3.6 On-device validation checklist

- [ ] `camilladsp --version` reports the new tag
- [ ] `journalctl -u camilladsp.service -b` — starts cleanly, `-w` waits, no config rejection
- [ ] `speaker-diagnostics dsp-info` — version, live config, state, rate adjust, buffer level
- [ ] `SubscribeState` push stream live: play/pause from a phone → `dsp_watch` reacts
      (PLL-gated unmute ordering intact)
- [ ] Sample-rate switch 44.1 ↔ 48 ↔ 96 kHz: `rate_watch` pushes `SetConfigJson`, audio
      resumes, no stale backlog, pop or cut-off tail
- [ ] Visualizer spectrum stream renders (`SubscribeSpectrum`)
- [ ] Idle CPU of `camilladsp` not regressed

### 3.7 Repo gates before push

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo llvm-cov --workspace --target x86_64-unknown-linux-gnu --fail-under-lines 85 --fail-under-functions 85
cargo build --target aarch64-unknown-linux-gnu --release --bins
```

### 3.8 Rollback

- The deploy script only preserves a `camilladsp-4.1.3` backup — it does **not** keep the
  previous beta. To roll back a beta, repeat §3.3–§3.5 with the old tag/rev (or keep a manual
  copy of `/usr/local/bin/camilladsp` before installing).
- Rust side: revert the commit. Binary tag and schema `rev` must move **together**; a client/
  schema skew against the deployed binary is only safe within the window proven by
  `ws_wire_format.rs`.

## 4. Per-change audit template

| PR | Change | Category | Our-side action | Verified? |
|---|---|---|---|---|
| #NNN | <title> | Protocol / Behavior / Perf / Platform-N/A / Deps | *None (observe on device)* / *Code* / *Config* / *Docs* | ✅ probe / ⬜ on-device |

Categories: **Protocol** (wire/schema → compile probe mandatory), **Behavior** (engine change
needing an on-device listen/observe step), **Perf**, **Platform-N/A** (a backend we do not run),
**Deps**. Platform-N/A rows are still written down, so a later config change that *enables* one
of them re-opens the finding.

## 5. Audit record — `v5.0.0-beta.2` → `v5.0.0-beta.3`

- **Released:** 2026-12-07 (prerelease, branch `next5`)
- **Old pin:** `1ea8b9c5518bf9df7ae612d3b51bd791ceb46269`
- **New pin:** `49ffe5be49fa49e1506fc081abeb7537e7a8169d` (both verified via `git ls-remote`)
- **Schema crate:** `5.0.0-beta.2` → `5.0.0-beta.3`

### 5.1 Per-change audit (all 19 release-note items)

| PR | Change | Category | Our-side action | Verified? |
|---|---|---|---|---|
| #565 | Publish websocket protocol as JSON Schema and reject unknown command fields | **Protocol** | Schema `rev` bump → 24 mechanical call-site fixes (unit → empty-struct variants, 23 in `client.rs`, 1 in `visualizer.rs`); wire format proven unchanged (§5.2.1); new `ws_wire_format.rs` guard; server now answers `Invalid` for unknown fields — our client already maps `WsReply::Invalid { error }`, and we only ever send typed commands (no hand-built command JSON in production) | ✅ compile probe + guard test |
| #569 | Fix threaded ALSA playback staying silent after a stall | Behavior (threaded backend) | **N/A today** — we run the native ALSA backend; no threaded-backend flag in `camilladsp.service` or `crossover.yml`. Re-audit if that backend is ever enabled | ⬜ n/a |
| #570 | Stop the rate controller's integral winding up at the limit | Behavior | None — `enable_rate_adjust: true`; expect steadier `GetRateAdjust` near the limit | ⬜ on-device |
| #573 | Drop the backlog after an ALSA playback restart | Behavior | None — directly benefits our `stop_on_rate_change` / `stop_on_inactive` restarts; listen test after a rate switch | ⬜ on-device |
| #574 | Leave late VB-Cable reads out of the Wasapi playback level | Platform-N/A | None (Windows Wasapi) | — |
| #575 | Trim a playback backlog of more than one chunk after a restart | Behavior | None — same cluster as #573 | ⬜ on-device |
| #576 | Accumulate directly with FMA in the convolution kernels | Perf | None — passthrough config has no Conv filters; free win if FIR/convolution is added later (NEON on aarch64) | — |
| #578 | Fix RACE subnormal decay and recycled buffer capacity | Perf/bugfix | None — no RACE processor configured; also fixes a latent recycled-buffer capacity bug broken since 4.0 | — |
| #577 | Reduce DSP processing overhead and expand benchmarks | Perf | None — lower CPU on the Pi 4; confirm via idle-CPU check | ⬜ on-device |
| #580 | Don't open a RawFile capture FIFO during config validation | Behavior (validation) | None — capture is ALSA; `rate_watch`'s `validate_config` path unaffected | — |
| #586 | Only trim the playback backlog for captures with their own clock | Behavior | None — our capture is ALSA (`has_own_clock() == true`), so trimming applies to us; part of the #573/#575 cluster | ⬜ on-device |
| #588 | Prime and trim playback starts in all backends like in ALSA | Behavior | None — cleaner starts after the `-w` wait / restart; listen test | ⬜ on-device |
| #589 | Wait for audio data without yielding the CPU | Perf | None — removes multi-ms real-time-thread delays (mostly macOS, helps everywhere) | — |
| #590 | CoreAudio: join the device's audio workgroup, size buffers from chunksize | Platform-N/A | None (macOS) | — |
| #593 | Keep the mute and the volume limit through volume changes | Behavior | **No code change** — we never send fader/volume/mute commands to CamillaDSP (amp owns volume/mute over I2C; no faders in `crossover.yml`). Read-only `GetVolume`/`GetMute` unaffected. Re-audit if CamillaDSP faders are ever adopted | ✅ code inspection |
| #591 | Deadbeat rate controller for steered clocks | Behavior | None — our rate adjust is resampler-based (`hw:Loopback` capture → `hw:sndrpihifiberry` playback; neither clock is steered). The steered-clock path (BlackHole pitch, USB gadget, loopback rate shift) is not ours; #570 still applies | ⬜ on-device |
| #594 | Update dependencies | Deps | `Cargo.lock` refresh; schema `rust-version` 1.90 → 1.95 ≤ our pinned toolchain 1.99.1 ✓; `parking_lot` 0.13, `audioadapter-sample` 5.2, `waveadapter` 0.3.1 | ✅ compile probe |
| #595 | Drain ALSA playback at end of stream | Behavior | None — at `stop_on_inactive` / silence stop, up to `queuelimit` (4) chunks now drain to the DAC instead of being cut; check tail latency by ear | ⬜ on-device |
| #598 | Play out the end of the stream before stopping playback | Behavior | None — same cluster as #595 | ⬜ on-device |

### 5.2 Schema-crate diff findings (verified against the two cargo checkouts)

1. **`protocol.rs` (#565).** `WsCommand` gains `#[serde(tag = "command", deny_unknown_fields)]`.
   Argument-less commands changed from **unit variants to empty struct variants** — serde never
   inspects a unit variant's fields, so struct variants are required to reject unknown ones.
   `SpectrumRequest`, `SpectrumSubscription` and `VuSubscription` also gained
   `deny_unknown_fields`.
   - **Wire format is unchanged**, proven by `crates/dsp/tests/ws_wire_format.rs`:
     `WsCommand::GetVersion {}` serializes to `{"command":"GetVersion"}` — byte-identical to the
     old unit variant — and arg-carrying commands keep their shape
     (`{"command":"SetConfigJson","value":"…"}`). A beta.3 client therefore still talks to a
     beta.2 binary during a rolling upgrade.
   - **Our side:** exactly 24 call sites needed ` {}` (23 in `crates/dsp/src/client.rs`, 1 in
     `crates/dsp/src/visualizer.rs`). Nothing else in the workspace constructs commands.
2. **`config/mod.rs`.**
   - `adjust_interval_s()` default **10.0 → 2.0 s**. Our `crossover.yml` does not set
     `adjust_interval_s` while `enable_rate_adjust: true`, so the rate-adjust loop now acts
     every 2 s instead of 10 s. No code change; observe `GetRateAdjust` behavior on device.
   - New `CaptureDevice::has_own_clock()` (supports #586) — not used by our code.
3. **`config/utils.rs`.**
   - New validation: `queuelimit` must be ≥ 1. Ours is 4 (and so are the `rate_watch` /
     `sources` test fixtures) — unaffected; suites green.
   - `config_diff` now ignores `description` fields: description-only edits no longer count as
     pipeline/mixer changes.
   - RawFile capture validation no longer *opens* the file (FIFO-safe, #580). We capture from
     ALSA — no effect on `rate_watch`'s validate-and-push path.
4. **`Cargo.toml`.** `rust-version` **1.90 → 1.95** (our `rust-toolchain.toml` pins `1.99.1` ✓);
   dependencies `parking_lot` 0.12.1 → 0.13.0, `audioadapter-sample` 5.1.0 → 5.2.0,
   `waveadapter` 0.3.0 → 0.3.1 (dev: `minijinja` 3.0 → 3.1) — all flow into `Cargo.lock`.

### 5.3 Probe results (commands actually run in this session)

| Command | Result |
|---|---|
| `cargo check -p speaker-dsp -p audio-manager -p speaker-diagnostics --all-targets` (pin bumped, unfixed) | **failed**: 24 × `E0533` "expected value, found struct variant", all in `speaker-dsp` |
| same command after the ` {}` fixes | exit 0 |
| `cargo check --workspace --all-targets` | exit 0 |
| `cargo test -p speaker-dsp -p audio-manager` | exit 0 (`dsp_integration`: 22 passed) |
| `cargo test -p speaker-dsp` (after version-fixture bump) | exit 0 (22 integration + 1 wire-format guard) |
| beta.3 `src/bin.rs` contains `#[macro_use]` | yes (line 17) → symver `sed` anchor still valid |
| beta.3 `docs/websocket_schema.json` | present (150 KB) |

### 5.4 Remaining work at time of writing

- [x] Repo gates: fmt / clippy / llvm-cov ≥ 85 % / aarch64 release build (§3.7) — all four green
      (`COV_EXIT=0`, lines 85.55 % / functions 87.18 % on the TOTAL row's line/function columns)
- [x] `scripts/build_camilladsp_pi.sh --build-only`, then full deploy (§3.5) — `DEPLOY_EXIT=0`,
      2026-12-08: beta.3 built (`49ffe5b-modified`), config validated pre-swap, service restarted
- [x] Static on-device checks: `--version` reports `5.0.0-beta.3`; `journalctl -u camilladsp.service`
      clean start; `dsp-info` (host-built probe copied to `/tmp`, removed after) shows version,
      live config, `Paused` (silence), rate adjust 1.000000, buffer 1065/1024, 0 clipped — all
      websocket commands answered by the beta.3 binary
- [ ] Listening checks: sample-rate switch 44.1 ↔ 48 ↔ 96 kHz, end-of-stream drain tail (§5.1
      #595/#598), stop/unmute ordering vs `dsp_watch`, spectrum stream, idle CPU
- [ ] PR + `CHANGELOG.md` `[Unreleased]` entry (entry drafted; PR link pending)

## 6. Rules distilled from this upgrade

1. **Never read the `master` changelog for 5.x** — it stops at 4.1.3; use branch `next5`.
2. **Pin the tag commit, verify it with `git ls-remote`**, and move the binary tag and schema
   `rev` in lockstep — skew is only safe within the window proven by `ws_wire_format.rs`.
3. **Bump `BUILD_DIR` on every upgrade** — a stale checkout hard-fails the revision gate instead
   of rebuilding.
4. **Diff `camilladsp-schema/` between revs before compiling** — it localizes protocol breaks
   (`protocol.rs`) and silent behavior changes (`config/*` defaults such as
   `adjust_interval_s`).
5. **Keep the wire-format guard test** — it is the rolling-upgrade contract and fails loudly if
   a future schema bump changes serialization.
6. **Audit platform-N/A changes explicitly** (Wasapi / CoreAudio / threaded ALSA) instead of
   skipping them, so enabling one of them later re-opens the finding.
7. **One probe per package group, then the workspace** — `speaker-dsp` fails first and hides the
   rest; only a full `--workspace --all-targets` check proves nothing else consumed the schema
   types (here: `screen-manager` and `speaker-diagnostics` via `speaker-dsp`).
