#!/usr/bin/env bash
set -euo pipefail
cargo test --locked --manifest-path server/Cargo.toml
cargo build --locked --manifest-path server/Cargo.toml
for test in http_smoke admin_smoke chat_smoke live_smoke email_http dataset_restore_smoke calendar_write_smoke common_chat_smoke; do
  python3 "server/tests/$test.py"
done
python3 -m unittest discover -s server/tools -p 'test_publish_android_release.py'
python3 -m unittest discover -s integrations/hermes-context/tests
npm run check --prefix plugins/switchboard-plugin-hermes
npm test --prefix plugins/switchboard-plugin-hermes
node server/tests/feedback_model.cjs
