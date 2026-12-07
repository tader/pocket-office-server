# Pocket Office server

Rust HTTP service and management web interface for [Pocket Office](https://github.com/tader/pocket-office-launcher), an experimental Psion/EPOC-inspired environment for the Gemini PDA.

The server provides SQLite-backed Office synchronization, conflict handling, calendar commands, chat, email, feedback, dataset backup/restore and an authenticated management UI. External service credentials stay in Switchboard. Android clients use a separate device bearer token.

## Run

Requires Rust and Cargo. Configure a random `POCKET_DEVICE_TOKEN` of at least 32 characters through your environment or secret manager, then run:

```sh
cargo run --locked --manifest-path server/Cargo.toml
```

The default listener is `127.0.0.1:8788`; `POCKET_LISTEN` and `POCKET_DB` select the listener and SQLite path. Put remote access behind an HTTPS reverse proxy. Never put tokens in URLs or commit local configuration.

For Docker, set the device token in your environment and run:

```sh
cd server
docker compose -f compose.example.yaml up --build
```

The example exposes only the loopback interface and persists data in a named volume. It contains no production configuration.

Optional integration settings include `SWITCHBOARD_URL`, `SWITCHBOARD_TOKEN` and `POCKET_CHAT_SOURCES`. Copy `server/chat-sources.example.json` to an ignored local configuration file and replace the placeholders. `compose.chat.example.yaml` adds the corresponding read-only mount. Provider credentials belong in Switchboard. `POCKET_CONTEXT_TOOL_TOKEN` is a distinct random secret for the trusted Hermes context bridge.

The management UI requires a trusted authenticating reverse proxy. Configure `POCKET_ADMIN_PROXY_KEY`, `POCKET_ADMIN_USERS` and `POCKET_PUBLIC_URL`; do not expose management routes without that boundary. Review the environment handling in `server/src/main.rs` for the available configuration.

## Checks

```sh
cargo test --locked --manifest-path server/Cargo.toml
cargo build --locked --manifest-path server/Cargo.toml
python3 server/tests/http_smoke.py
```

Most tests use temporary databases, generated or synthetic credentials and local mock services. Browser tests additionally require Playwright. Device and cross-component integration checks require the Android repositories and explicit device selection; they are not prerequisites for running the server.

## Repository layout

- `server/`: Rust service, web UI, Docker examples and tests.
- `integrations/hermes-context/`: trusted Hermes context-tool bridge and Python tests.
- `plugins/switchboard-plugin-hermes/`: Switchboard adapter and Node tests.

The Android UI toolkit, shared native core, feature modules and launcher live in separate repositories linked from the launcher README. Clone `pocket-office-core` beside this repository for native/server integration checks. Configure `POCKET_ANDROID_ROOT` for tests that require the assembled Android sources.

This is a source snapshot of work in progress. Local credentials, databases, deployment configuration, logs and screenshots are excluded.

## CI and release delivery

GitHub Actions checks every branch and pull request. Release Please manages versioned releases and artifact delivery. See [CI/CD, dependency pins, signing, and server images](https://github.com/tader/pocket-office-launcher/blob/main/docs/ci-cd.md).

## Publish an Android update

`server/tools/publish_android_release.py` sends an existing signed APK through the server's manual release API; it does not rebuild or restart the server. Use the same APK published on the launcher's GitHub release. First compare its package, signing certificate and version code with the installed client and current server release.

```sh
python3 server/tools/publish_android_release.py --apk pocket-office.apk \
  --version-code 123 --version-name 0.2.0 \
  --expected-signer <sha256-certificate-fingerprint> --dry-run
```

To publish, supply `POCKET_ADMIN_PROXY_KEY` and `POCKET_ADMIN_USER` through the private environment, remove `--dry-run`, and add `--server <approved-https-origin>` (or an authenticated loopback tunnel) and `--origin <public-origin>`. Use a fixed `--release-id <uuid>` to retry safely. The tool rejects redirects and checks the server's returned size, version and SHA-256 against the APK. Never commit credentials or administrative endpoints.

## Human Chat broker compatibility

The server advertises `humanChatBrokerProtocol=1`. Core uses the bounded, human-only `/v1/chat/human-conversations` cursor index and scoped `/v1/chat/human-conversations/{id}` lookup to validate Chat operations without loading a mixed human/agent directory. Caller authentication remains the normal device token, retained in Core. Chat never receives that token.

Core supplies `X-Pocket-Dataset` and `X-Pocket-Generation` on broker requests. Both must match the current archive identity or the request fails with `chat_dataset_changed` before dispatch. Clients which omit both retain their existing behavior. This is a compatibility requirement for the new broker, not a separately scoped server credential.
