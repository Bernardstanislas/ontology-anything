# Contributing

Thanks for helping. Bug reports, new providers, new strategies, and gold documents are all welcome.

## Set up

```bash
git clone https://github.com/gogoymh/ontology-anything && cd ontology-anything
cargo test                      # unit, integration and CLI tests, all offline
cargo run -- doctor             # what your machine is missing, if anything
```

Tests never touch the network: they use mock providers and recorded model responses
(`datasets/gold/cassettes`). Install `ffmpeg` to run the video tests.

## Before you open a pull request

```bash
cargo fmt --all                 # CI fails on any rustfmt difference
scripts/check_ci.sh             # runs fmt --check and both CI clippy commands
cargo test --locked
cargo run --release --bin ontology_bench -- --accuracy --efficiency --check   # if you touched src/pipeline
```

To run `scripts/check_ci.sh` automatically before every push:

```bash
git config core.hooksPath .githooks
```

The benchmark replays real model answers, so it costs nothing. If your change moves a
score, say by how much in the pull request and update the tables in `README.md` and
`docs/benchmark-results.md`.

## Where things go

| You want to | Start here |
|---|---|
| Add a model backend (Ollama, vLLM, a native cloud API) | Implement `ModelProvider` in `src/provider/` |
| Try a new extraction pipeline | Implement `ExtractionStrategy` in `src/pipeline/` and register it in `StrategyRegistry` |
| Support a new file type | `src/preprocess/` (detection is by magic bytes, then MIME) |
| Add an output format | `src/serializer/`; it must be a lossless projection of `OntologyIR` |
| Change the CLI | `src/main.rs` (arguments) and `src/cli.rs` (testable helpers); tests in `tests/cli.rs` |
| Teach agents something new | `skills/ontology-anything/SKILL.md` (agent-agnostic Agent Skills format, embedded in the binary for all agents) |

## Conventions

- Log with `tracing`, in English, with structured fields (`info!(entities = n, "...")`).
- A fact the engine cannot verify goes to `held` with a reason. Never drop it silently.
- Keep commits small, with an imperative subject line (`feat: ...`, `fix: ...`, `docs: ...`).
- Add a line to `CHANGELOG.md` under **Unreleased** for anything a user would notice.

By contributing you agree that your work is released under the [Apache License 2.0](LICENSE).
