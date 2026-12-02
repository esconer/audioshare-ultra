# `audioshare-sim-tests`

Deterministic closed-loop audio, network, Smart Auto, and packet-trace replay tests exercising `audioshare-protocol`, `audioshare-host-engine::sim_internals`, and `audioshare-client-engine::sim_internals`.

## Running the test suites

Fast default suites (`<15s` typical for the simulation suites; lossless paths run noticeably faster than unoptimized debug-mode Opus):

```bash
cargo test -p audioshare-sim-tests
```

Include long-duration dwell / lockout / sweep stress tests marked `#[ignore]`:

```bash
cargo test -p audioshare-sim-tests -- --ignored
```

Run a specific suite:

```bash
cargo test -p audioshare-sim-tests --test wifi_and_audio_quality
cargo test -p audioshare-sim-tests --test smart_auto_and_clumps
cargo test -p audioshare-sim-tests --test trace_replay_tests
```

Check lint cleanliness:

```bash
cargo clippy -p audioshare-sim-tests --all-targets -- -D warnings
```

## Using `sim_probe` for debugging and regressions

List presets, transport models, codecs, and continuous test signals:

```bash
cargo run -p audioshare-sim-tests --bin sim_probe -- --list
```

Run a preset scenario with chronological protocol/buffering events:

```bash
cargo run -p audioshare-sim-tests --bin sim_probe -- --scenario wifi_dolby_session2 --events
```

Custom closed-loop run with 190 ms Wi-Fi ramp, 26.67 ms HAL (Dolby 1280-frame burst), and WAV export (`ref.wav`, `out.wav`, `diff.wav` in 32-bit IEEE float):

```bash
cargo run --release -p audioshare-sim-tests --bin sim_probe -- \
  --codec smart_auto \
  --signal slow_high_duo \
  --transport wifi_ramp190 \
  --hal-ms 26.67 \
  --secs 22 \
  --events \
  --dump-wav /tmp/audioshare_probe_wavs
```

Replay a recorded packet-arrival CSV trace (`seq,send_ms,arrival_ms,lost,subframes,codec_mode`):

```bash
cargo run -p audioshare-sim-tests --bin sim_probe -- \
  --trace-in path/to/trace.csv \
  --signal slow_high_duo \
  --hal-ms 26.67 \
  --events \
  --csv
```

## Trace CSV format

```csv
seq,send_ms,arrival_ms,lost,subframes,codec_mode
0,0.000,2.300,0,4,opus_160k
4,10.000,12.100,0,4,opus_160k
8,20.000,0.000,1,4,opus_160k
```

Supported `codec_mode` values: `lossless_16`, `lossless_24`, `raw_pcm16`, `opus_<kbps>k` (for example `opus_160k`, `opus_256k`), and `silence_heartbeat`.
